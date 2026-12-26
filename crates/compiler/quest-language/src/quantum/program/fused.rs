//! Checked fusion-order contraction and strictly terminal `FusedRegion`.
use super::{
	BoundRegion, BoundSnapshotId, DependencyEdge, DependencyKind, FusedSnapshotId, ProgramLimits,
	QuantumRegionBuilder, RegionSnapshotId, fresh_fused_snapshot_id, snapshot::add_retained,
};
use crate::{
	angle::ParameterId,
	quantum::{
		Error, Instruction, OccurrenceId, ProvenanceGraph, Result, RetainedStorage,
		storage::StorageUsage,
	},
};
use std::{
	collections::{BTreeMap, BTreeSet},
	mem::size_of,
	sync::Arc,
};

/// Checked contraction witness verifying that a fusion order preserves every
/// mandatory dependency edge and collapses only valid contiguous factors.
#[derive(Debug, Clone)]
pub struct VerifiedFusionOrder {
	pub(super) source: BoundSnapshotId,
	pub(super) instructions: Vec<Instruction>,
	pub(super) dependencies: Vec<DependencyEdge>,
	pub(super) provenance: Arc<ProvenanceGraph>,
	pub(super) is_identity: bool,
}

impl VerifiedFusionOrder {
	/// Build and verify a fusion contraction against an immutable `BoundRegion`.
	///
	/// Checks that:
	/// - every output instruction belongs to the source owner and has a unique ID;
	/// - every output provenance node exists in `provenance` and covers source history;
	/// - every output operation is valid for the source register shape;
	/// - all dependencies refer to output IDs and are strictly forward-ordered;
	/// - consecutive output uses of each wire have a `Quantum` edge;
	/// - surviving input operations stay in order on shared wires unless
	///   their commutation is established exactly;
	/// - mandatory non-`Quantum` edges from `source` are preserved or explicitly
	///   satisfied by a valid provenance-tracked collapse;
	/// - all resource ceilings fit within `source.limits()`.
	///
	/// # Errors
	/// Rejects invalid IDs, fabricated effects, dropped mandatory dependencies,
	/// cycles, provenance violations, or exhausted region limits.
	pub fn verify(
		source: &BoundRegion,
		instructions: Vec<Instruction>,
		dependencies: Vec<DependencyEdge>,
		provenance: Arc<ProvenanceGraph>,
	) -> Result<Self> {
		let owner = source
			.instructions
			.first()
			.map(|i| i.id.owner)
			.or_else(|| source.bindings.keys().next().map(|p| p.owner))
			.or_else(|| instructions.first().map(|i| i.id.owner));
		let mut validator =
			QuantumRegionBuilder::with_limits(source.num_qubits, source.num_bits, source.limits)?;
		if let Some(owner) = owner {
			validator.owner = owner;
		}
		if instructions.len() > source.limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		if dependencies.len() > source.limits.max_dependencies {
			return Err(Error::Budget("dependency count"));
		}
		let positions = check_order(&instructions, &dependencies)?;
		for instruction in &instructions {
			provenance.node(instruction.provenance)?;
			if Some(instruction.id.owner) != owner {
				return Err(Error::InvalidId);
			}
			validator.validate_bound_operation(&instruction.operation, 0)?;
		}
		super::publication::check_wire_edges(&instructions, &dependencies)?;
		super::publication::check_survivors(&source.instructions, &positions)?;
		// Every non-quantum edge whose endpoints survive directly must remain present
		// with the same or stronger ordering.
		let retained_mandatory: BTreeSet<_> = dependencies
			.iter()
			.filter(|edge| edge.kind != DependencyKind::Quantum)
			.map(|edge| (edge.before, edge.after))
			.collect();
		for edge in &source.dependencies {
			if edge.kind == DependencyKind::Quantum {
				continue;
			}
			if positions.contains_key(&edge.before)
				&& positions.contains_key(&edge.after)
				&& !retained_mandatory.contains(&(edge.before, edge.after))
			{
				return Err(Error::Unsupported("lost mandatory dependency"));
			}
		}
		// Non-fusable effectful instructions must not be dropped by fusion.
		for instruction in &source.instructions {
			if (instruction.operation.contains_stochastic()
				|| matches!(
					instruction.operation,
					crate::quantum::Operation::Conditional { .. }
						| crate::quantum::Operation::Oracle { .. }
				))
				&& !positions.contains_key(&instruction.id)
			{
				return Err(Error::Unsupported("fusion dropped fixed operation"));
			}
		}
		Ok(Self {
			source: source.snapshot_id,
			instructions,
			dependencies,
			provenance,
			is_identity: false,
		})
	}

	/// Build a fusion witness specifically for an unchanged `BoundRegion` order.
	/// # Errors
	/// Rejects invalid plans or exhausted snapshot resources.
	pub fn identity(source: &BoundRegion) -> Result<Self> {
		check_order(&source.instructions, &source.dependencies)?;
		Ok(Self {
			source: source.snapshot_id,
			instructions: source.instructions.clone(),
			dependencies: source.dependencies.clone(),
			provenance: Arc::clone(&source.provenance),
			is_identity: true,
		})
	}
}

pub(super) fn check_order(
	instructions: &[Instruction],
	dependencies: &[DependencyEdge],
) -> Result<BTreeMap<OccurrenceId, usize>> {
	let positions: BTreeMap<_, _> = instructions
		.iter()
		.enumerate()
		.map(|(index, instruction)| (instruction.id, index))
		.collect();
	if positions.len() != instructions.len() {
		return Err(Error::InvalidId);
	}
	for edge in dependencies {
		let before = positions.get(&edge.before).ok_or(Error::InvalidId)?;
		let after = positions.get(&edge.after).ok_or(Error::InvalidId)?;
		if before >= after {
			return Err(Error::Cycle);
		}
	}
	Ok(positions)
}

/// Strictly terminal post-fusion finite region (immutable, read-only).
/// No conversion exists back to `QuantumRegion`, `BoundRegion`, or `RegionPlan`.
#[derive(Debug, Clone)]
pub struct FusedRegion {
	storage: StorageUsage,
	snapshot_id: FusedSnapshotId,
	source_bound_snapshot_id: BoundSnapshotId,
	source_region_snapshot_id: RegionSnapshotId,
	num_qubits: usize,
	num_bits: usize,
	instructions: Vec<Instruction>,
	bindings: BTreeMap<ParameterId, f64>,
	limits: ProgramLimits,
	dependencies: Vec<DependencyEdge>,
	provenance: Arc<ProvenanceGraph>,
}

impl FusedRegion {
	pub(super) fn from_verified(source: BoundRegion, order: VerifiedFusionOrder) -> Result<Self> {
		if order.source != source.snapshot_id {
			return Err(Error::InvalidId);
		}
		let validator =
			QuantumRegionBuilder::with_limits(source.num_qubits, source.num_bits, source.limits)?;
		let mut staged = validator.storage.stage();
		let mut bytes = size_of::<Self>();
		add_retained(
			&mut bytes,
			order
				.instructions
				.capacity()
				.checked_mul(size_of::<Instruction>())
				.ok_or(Error::Budget("fused storage"))?,
		)?;
		add_retained(
			&mut bytes,
			order
				.dependencies
				.capacity()
				.checked_mul(size_of::<DependencyEdge>())
				.ok_or(Error::Budget("fused storage"))?,
		)?;
		add_retained(
			&mut bytes,
			source
				.bindings
				.len()
				.checked_mul(const { size_of::<(ParameterId, f64)>() + 5 * size_of::<usize>() })
				.ok_or(Error::Budget("fused storage"))?,
		)?;
		let history = order.provenance.retained_bytes()?;
		add_retained(&mut bytes, history)?;
		for instruction in &order.instructions {
			if let Some(span) = &instruction.source {
				add_retained(
					&mut bytes,
					span.source()
						.len()
						.checked_add(const { 3 * size_of::<usize>() })
						.ok_or(Error::Budget("fused storage"))?,
				)?;
			}
			add_retained(&mut bytes, instruction.operation.operand_storage_bytes()?)?;
			add_retained(&mut bytes, staged.operation(&instruction.operation)?)?;
			add_retained(&mut bytes, instruction.angle_target_storage_bytes()?)?;
		}
		let storage = staged.admit(source.limits.max_matrix_bytes)?;
		let metadata = bytes
			.checked_sub(storage.matrix_bytes)
			.and_then(|value| value.checked_sub(history))
			.and_then(|value| value.checked_sub(size_of::<Self>()))
			.ok_or(Error::Budget("fused region storage"))?;
		if !order.is_identity
			&& (history > source.limits.max_provenance_bytes
				|| !source.limits.fits_metadata(metadata))
		{
			return Err(Error::Budget("fused region storage"));
		}
		Ok(Self {
			storage,
			snapshot_id: fresh_fused_snapshot_id()?,
			source_bound_snapshot_id: source.snapshot_id,
			source_region_snapshot_id: source.source_snapshot_id,
			num_qubits: source.num_qubits,
			num_bits: source.num_bits,
			instructions: order.instructions,
			bindings: source.bindings,
			limits: source.limits,
			dependencies: order.dependencies,
			provenance: order.provenance,
		})
	}

	#[must_use]
	pub const fn snapshot_id(&self) -> FusedSnapshotId {
		self.snapshot_id
	}
	#[must_use]
	pub const fn source_bound_snapshot_id(&self) -> BoundSnapshotId {
		self.source_bound_snapshot_id
	}
	#[must_use]
	pub const fn source_region_snapshot_id(&self) -> RegionSnapshotId {
		self.source_region_snapshot_id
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
	pub(crate) fn into_instructions(self) -> Vec<Instruction> {
		self.instructions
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
	pub const fn bindings(&self) -> &BTreeMap<ParameterId, f64> {
		&self.bindings
	}
	#[must_use]
	pub const fn limits(&self) -> ProgramLimits {
		self.limits
	}
	#[must_use]
	pub const fn matrix_bytes(&self) -> usize {
		self.storage.matrix_bytes
	}
	#[must_use]
	pub const fn storage_walk_bytes(&self) -> usize {
		self.storage.walk_bytes
	}
	#[must_use]
	pub const fn storage_walk_work(&self) -> usize {
		self.storage.walk_work
	}
	/// Longest dependency path excluding sampling order, counting each operation once.
	#[must_use]
	pub fn dependency_depth(&self) -> usize {
		super::depth::instruction_depths(&self.instructions, &self.dependencies, |_| false).0
	}
	#[must_use]
	pub fn requires_density_matrix(&self) -> bool {
		self.instructions
			.iter()
			.any(|instruction| instruction.operation.contains_channel())
	}
	#[must_use]
	pub fn stochastic_order(&self) -> Vec<OccurrenceId> {
		self.instructions
			.iter()
			.filter(|instruction| instruction.operation.contains_stochastic())
			.map(|instruction| instruction.id)
			.collect()
	}
	/// Count retained oracle occurrences recursively, including nested `Conditional`s.
	/// # Errors
	/// Rejects query-count overflow.
	pub fn oracle_query_count(&self) -> Result<usize> {
		self.instructions
			.iter()
			.try_fold(0usize, |total, instruction| {
				total
					.checked_add(instruction.operation.nested_oracle_query_count()?)
					.ok_or(Error::Budget("oracle queries"))
			})
	}
	/// Conservative live fused-region bytes including distinct matrix allocations.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		self.retained_bytes_with(&mut RetainedStorage::default())
	}
	/// Include metadata for this fused region and payloads new to the walk.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn retained_bytes_with(&self, storage: &mut RetainedStorage) -> Result<usize> {
		storage.measure(|walk| {
			let mut bytes = size_of::<Self>();
			add_retained(
				&mut bytes,
				self.instructions
					.capacity()
					.checked_mul(size_of::<Instruction>())
					.ok_or(Error::Budget("fused storage"))?,
			)?;
			add_retained(
				&mut bytes,
				self.dependencies
					.capacity()
					.checked_mul(size_of::<DependencyEdge>())
					.ok_or(Error::Budget("fused storage"))?,
			)?;
			add_retained(
				&mut bytes,
				self.bindings
					.len()
					.checked_mul(const { size_of::<(ParameterId, f64)>() + 5 * size_of::<usize>() })
					.ok_or(Error::Budget("fused storage"))?,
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
							.ok_or(Error::Budget("fused storage"))?,
					)?;
				}
				add_retained(&mut bytes, instruction.operation.operand_storage_bytes()?)?;
				add_retained(&mut bytes, walk.operation(&instruction.operation)?)?;
				add_retained(&mut bytes, instruction.angle_target_storage_bytes()?)?;
			}
			Ok(bytes)
		})
	}
}
