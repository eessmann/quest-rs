//! Bound finite quantum region, replacement admission, dependency depth, and plan checks.
use super::{
	BoundSnapshotId, DependencyEdge, DependencyKind, FusedRegion, ProgramLimits,
	QuantumRegionBuilder, RegionPlan, RegionSnapshotId, VerifiedFusionOrder,
	fresh_bound_snapshot_id, fused::check_order, snapshot::add_retained,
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

/// An immutable executable snapshot tied to its original binding source.
/// Source identity is retained through checked publication.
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
		storage.measure(|walk| self.measure(walk))
	}
	fn measure(&self, storage: &mut StagedStorage<'_>) -> Result<usize> {
		let mut bytes = size_of::<Self>();
		add_retained(
			&mut bytes,
			self.instructions
				.capacity()
				.checked_mul(size_of::<Instruction>())
				.ok_or(Error::Budget("bound storage"))?,
		)?;
		add_retained(
			&mut bytes,
			self.dependencies
				.capacity()
				.checked_mul(size_of::<DependencyEdge>())
				.ok_or(Error::Budget("bound storage"))?,
		)?;
		add_retained(
			&mut bytes,
			self.bindings
				.len()
				.checked_mul(const { size_of::<(ParameterId, f64)>() + 5 * size_of::<usize>() })
				.ok_or(Error::Budget("bound storage"))?,
		)?;
		add_retained(&mut bytes, self.provenance.retained_bytes()?)?;
		for instruction in &self.instructions {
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
		check_order(&self.instructions, &self.dependencies).map(drop)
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
	/// Consume a candidate into the inputs for checked rewrite publication.
	#[must_use]
	pub fn into_rewrite_parts(
		self,
	) -> (Vec<Instruction>, Vec<DependencyEdge>, Arc<ProvenanceGraph>) {
		(self.instructions, self.dependencies, self.provenance)
	}

	/// Consume a bound region through a verified fusion order into a strictly
	/// terminal `FusedRegion`. Cannot convert back to `BoundRegion` or `RegionPlan`.
	/// # Errors
	/// Rejects foreign witnesses, invalid storage accounting, or exceeded limits.
	pub fn into_fused(self, order: VerifiedFusionOrder) -> Result<FusedRegion> {
		FusedRegion::from_verified(self, order)
	}

	/// Publish a checked exact portable rewrite over this bound region.
	///
	/// Preserves `source_snapshot_id` and `bindings` immutably, rejects any
	/// fabricated numerical, channel, oracle, conditional, measurement, or reset
	/// operation not present in the input, preserves mandatory non-`Quantum`
	/// edges, validates limits, and mints a fresh `BoundSnapshotId`.
	/// Each consecutive use of an output wire needs a `Quantum` edge. The
	/// rewrite certificate is responsible for justifying any reordering.
	///
	/// # Errors
	/// Rejects invalid IDs, fabricated effects/payloads, dropped mandatory
	/// dependencies, cyclic dependencies, or exceeded limits.
	pub fn publish_exact_rewrite(
		mut self,
		instructions: Vec<Instruction>,
		dependencies: Vec<DependencyEdge>,
		provenance: Arc<ProvenanceGraph>,
	) -> Result<Self> {
		let owner = self.provenance.owner();
		if provenance.owner() != owner {
			return Err(Error::InvalidId);
		}
		let mut validator =
			QuantumRegionBuilder::with_limits(self.num_qubits, self.num_bits, self.limits)?;
		validator.owner = owner;
		if instructions.len() > self.limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		if dependencies.len() > self.limits.max_dependencies {
			return Err(Error::Budget("dependency count"));
		}
		let source_ids: BTreeSet<_> = self.instructions.iter().map(|i| i.id).collect();
		let mut ids = BTreeSet::new();
		for instruction in &instructions {
			provenance.node(instruction.provenance)?;
			if !provenance.owns(instruction.id) || !ids.insert(instruction.id) {
				return Err(Error::InvalidId);
			}
			// Exact portable rewrites may emit gates, global phases, and barriers,
			// or retain existing opaque/effectful occurrences by ID.
			if instruction.operation.contains_non_unitary_or_opaque()
				&& !source_ids.contains(&instruction.id)
			{
				return Err(Error::Unsupported(
					"exact rewrite cannot introduce numerical or effectful operations",
				));
			}
			validator.validate_bound_operation(&instruction.operation, 0)?;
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
			if !ids.contains(&edge.before)
				|| !ids.contains(&edge.after)
				|| !retained_mandatory.contains(&(edge.before, edge.after, edge.kind))
			{
				return Err(Error::Unsupported("lost mandatory dependency"));
			}
		}
		super::publication::check_wire_edges(&instructions, &dependencies)?;
		self.instructions = instructions;
		self.dependencies = dependencies;
		self.provenance = provenance;
		self.snapshot_id = fresh_bound_snapshot_id()?;
		self.check_plan()?;
		let mut staged = validator.storage.stage();
		let bytes = self.measure(&mut staged)?;
		self.storage = staged.admit(self.limits.max_matrix_bytes)?;
		let history = self.provenance.retained_bytes()?;
		let metadata = bytes
			.checked_sub(self.storage.matrix_bytes)
			.and_then(|bytes| bytes.checked_sub(history))
			.and_then(|bytes| bytes.checked_sub(size_of::<Self>()))
			.ok_or(Error::Budget("compiled region storage"))?;
		if history > self.limits.max_provenance_bytes || !self.limits.fits_metadata(metadata) {
			return Err(Error::Budget("compiled region storage"));
		}
		Ok(self)
	}
}
