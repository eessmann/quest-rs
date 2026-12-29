//! Bound finite quantum region, replacement admission, dependency depth, and plan checks.
use super::{
	BoundSnapshotId, DependencyEdge, DependencyKind, ProgramLimits, QuantumRegionBuilder,
	RegionPlan, RegionSnapshotId, fused::check_order, snapshot::add_retained,
};
use crate::{
	angle::ParameterId,
	quantum::{
		Error, Instruction, ProvenanceGraph, Result, RetainedStorage,
		storage::{StagedStorage, StorageUsage},
	},
};
use std::{
	collections::{BTreeMap, BTreeSet},
	mem::size_of,
	sync::Arc,
};

/// An immutable executable with the identity of the region that was bound.
/// Proposed instructions can be checked but cannot acquire this binding.
///
/// ```compile_fail,E0599
/// use quest_language::quantum::BoundRegion;
/// fn adopt(source: BoundRegion, other: BoundRegion) {
///     source.publish_exact_rewrite(other.instructions().to_vec(),
///         other.dependencies().to_vec(), other.provenance_arc().clone());
/// }
/// ```
///
/// ```compile_fail,E0599
/// use quest_language::quantum::BoundRegion;
/// fn adopt(candidate: BoundRegion, source: &BoundRegion) -> BoundRegion {
///     candidate.preserve_source_snapshot(source)
/// }
/// ```
#[derive(Debug, Clone)]
pub struct BoundRegion {
	pub(super) storage: StorageUsage,
	pub(crate) num_qubits: usize,
	pub(crate) num_bits: usize,
	pub(crate) source_snapshot_id: RegionSnapshotId,
	pub(crate) snapshot_id: BoundSnapshotId,
	pub(crate) instructions: Vec<Instruction>,
	pub(crate) bindings: BTreeMap<ParameterId, f64>,
	pub(crate) limits: ProgramLimits,
	pub(crate) dependencies: Vec<DependencyEdge>,
	pub(crate) provenance: Arc<ProvenanceGraph>,
}
impl BoundRegion {
	/// Distinct padded matrix bytes, including nested oracle and channel data.
	#[must_use]
	pub const fn matrix_bytes(&self) -> usize {
		self.storage.matrix_bytes
	}
	/// Conservative scratch for the identity indices in a retained storage walk.
	#[must_use]
	pub const fn storage_walk_bytes(&self) -> usize {
		self.storage.walk_bytes
	}
	/// Operation and payload visits in a fresh retained storage walk.
	#[must_use]
	pub const fn storage_walk_work(&self) -> usize {
		self.storage.walk_work
	}
	/// Conservative live bound-program bytes used by optimizer admission.
	/// # Errors
	/// Rejects size arithmetic overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		self.retained_bytes_with(&mut RetainedStorage::default())
	}
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn retained_bytes_with(&self, storage: &mut RetainedStorage) -> Result<usize> {
		storage.measure(|walk| self.measure_live(walk))
	}

	pub(in crate::quantum) fn measure_live(
		&self,
		storage: &mut StagedStorage<'_>,
	) -> Result<usize> {
		self.measure(
			&self.instructions,
			self.instructions.capacity(),
			self.dependencies.capacity(),
			self.provenance(),
			storage,
		)
	}

	pub(super) fn measure(
		&self,
		instructions: &[Instruction],
		instruction_capacity: usize,
		dependency_capacity: usize,
		provenance: &ProvenanceGraph,
		storage: &mut StagedStorage<'_>,
	) -> Result<usize> {
		let mut bytes = size_of::<Self>();
		add_retained(
			&mut bytes,
			self.bindings
				.len()
				.checked_mul(const { size_of::<(ParameterId, f64)>() + 5 * size_of::<usize>() })
				.ok_or(Error::Budget("bound storage"))?,
		)?;
		add_retained(
			&mut bytes,
			Self::schedule_bytes(
				instructions,
				instruction_capacity,
				dependency_capacity,
				provenance,
				storage,
			)?,
		)?;
		Ok(bytes)
	}

	pub(super) fn schedule_bytes(
		instructions: &[Instruction],
		instruction_capacity: usize,
		dependency_capacity: usize,
		provenance: &ProvenanceGraph,
		storage: &mut StagedStorage<'_>,
	) -> Result<usize> {
		let mut bytes = 0;
		add_retained(
			&mut bytes,
			instruction_capacity
				.checked_mul(size_of::<Instruction>())
				.ok_or(Error::Budget("bound storage"))?,
		)?;
		add_retained(
			&mut bytes,
			dependency_capacity
				.checked_mul(size_of::<DependencyEdge>())
				.ok_or(Error::Budget("bound storage"))?,
		)?;
		add_retained(&mut bytes, provenance.retained_bytes()?)?;
		for instruction in instructions {
			if let Some(source) = &instruction.source {
				add_retained(
					&mut bytes,
					source
						.source()
						.len()
						.checked_add(const { 3 * size_of::<usize>() })
						.ok_or(Error::Budget("bound storage"))?,
				)?;
			}
			add_retained(&mut bytes, instruction.operation.operand_storage_bytes()?)?;
			add_retained(&mut bytes, storage.operation(&instruction.operation)?)?;
			add_retained(&mut bytes, instruction.angle_target_storage_bytes()?)?;
		}
		Ok(bytes)
	}
	#[must_use]
	pub const fn snapshot_id(&self) -> BoundSnapshotId {
		self.snapshot_id
	}
	#[must_use]
	pub const fn source_snapshot_id(&self) -> RegionSnapshotId {
		self.source_snapshot_id
	}
	#[must_use]
	pub fn dependencies(&self) -> &[DependencyEdge] {
		&self.dependencies
	}
	#[must_use]
	pub fn provenance(&self) -> &ProvenanceGraph {
		&self.provenance
	}
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.num_qubits
	}
	#[must_use]
	pub const fn num_bits(&self) -> usize {
		self.num_bits
	}
	#[must_use]
	pub fn instructions(&self) -> &[Instruction] {
		&self.instructions
	}
	/// Longest dependency path excluding sampling order, counting each operation once.
	#[must_use]
	pub fn dependency_depth(&self) -> usize {
		self.dependency_depths_by(|_| false).0
	}
	pub(super) fn dependency_depths_by(
		&self,
		selected: impl Fn(&Instruction) -> bool,
	) -> (usize, usize) {
		super::depth::instruction_depths(&self.instructions, &self.dependencies, selected)
	}
	/// Check instruction identities and dependency order before publishing the plan.
	/// # Errors
	/// Rejects duplicate or unknown instruction IDs and dependencies out of order.
	pub fn plan(self) -> Result<RegionPlan> {
		self.check_plan()?;
		Ok(RegionPlan(self))
	}
	fn check_plan(&self) -> Result<()> {
		check_order(&self.instructions, &self.dependencies)
	}
	#[must_use]
	pub const fn binding_storage(&self) -> &BTreeMap<ParameterId, f64> {
		&self.bindings
	}
	#[must_use]
	pub const fn limits(&self) -> ProgramLimits {
		self.limits
	}
	#[must_use]
	pub const fn provenance_arc(&self) -> &Arc<ProvenanceGraph> {
		&self.provenance
	}
	/// Check the structural obligations of a proposed exact rewrite.
	///
	/// This validates ordering, effects and dependencies. Only the compiler
	/// can link the two executable snapshots with a live rewrite claim.
	///
	/// # Errors
	/// Rejects invalid identities, altered effects, missing dependencies,
	/// cycles or exceeded limits.
	pub fn check_exact_rewrite(
		&self,
		instructions: &[Instruction],
		dependencies: &[DependencyEdge],
		provenance: &ProvenanceGraph,
	) -> Result<()> {
		let owner = self.provenance.owner();
		if provenance.owner() != owner {
			return Err(Error::InvalidId);
		}
		let mut validator =
			QuantumRegionBuilder::with_limits(self.num_qubits, self.num_bits, self.limits)?;
		validator.records.owner = owner;
		if instructions.len() > self.limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		if dependencies.len() > self.limits.max_dependencies {
			return Err(Error::Budget("dependency count"));
		}
		let mut fixed: BTreeMap<_, _> = self
			.instructions
			.iter()
			.filter(|i| i.operation.contains_non_unitary_or_opaque())
			.map(|i| (i.id, i))
			.collect();
		for instruction in instructions {
			provenance.node(instruction.provenance)?;
			if !provenance.owns(instruction.id) {
				return Err(Error::InvalidId);
			}
			validator.validate_bound_operation(&instruction.operation, 0)?;
			if instruction.operation.contains_non_unitary_or_opaque()
				&& fixed.remove(&instruction.id) != Some(instruction)
			{
				return Err(Error::Unsupported("exact rewrite changed fixed operation"));
			}
		}
		if !fixed.is_empty() {
			return Err(Error::Unsupported("exact rewrite dropped fixed operation"));
		}
		let retained_mandatory: BTreeSet<_> = dependencies
			.iter()
			.filter(|edge| edge.kind != DependencyKind::Quantum)
			.map(|edge| (edge.before, edge.after, edge.kind))
			.collect();
		for edge in &self.dependencies {
			if edge.kind == DependencyKind::Quantum {
				continue;
			}
			if !retained_mandatory.contains(&(edge.before, edge.after, edge.kind)) {
				return Err(Error::Unsupported("lost mandatory dependency"));
			}
		}
		check_order(instructions, dependencies)?;
		super::publication::check_wire_edges(instructions, dependencies)?;
		let mut staged = validator.records.storage.stage();
		let bytes = self.measure(
			instructions,
			instructions.len(),
			dependencies.len(),
			provenance,
			&mut staged,
		)?;
		let storage = staged.admit(self.limits.max_matrix_bytes)?;
		let history = provenance.retained_bytes()?;
		let metadata = bytes
			.checked_sub(storage.matrix_bytes)
			.and_then(|n| n.checked_sub(history))
			.and_then(|n| n.checked_sub(size_of::<Self>()))
			.ok_or(Error::Budget("compiled region storage"))?;
		if history > self.limits.max_provenance_bytes || !self.limits.fits_metadata(metadata) {
			return Err(Error::Budget("compiled region storage"));
		}
		Ok(())
	}
}
