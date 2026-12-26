//! Terminal publication stays inside the compiler's admitted fusion paths.
use super::Products;
use crate::{
	BoundRegion, BoundSnapshotId, DependencyEdge, Error, FusedSnapshotId, Instruction,
	OccurrenceId, Operation, ParameterId, ProgramLimits, ProvenanceGraph, RegionSnapshotId, Result,
	VerifiedFusionOrder, fresh_fused_snapshot_id,
};
use quest_language::quantum::RetainedStorage;
use std::{collections::BTreeMap, sync::Arc};

/// A terminal region produced by the compiler's numerical fusion passes.
///
/// Its instructions cannot re-enter portable compilation. Only the compiler
/// can associate its products with the bound source and a new snapshot.
///
/// ```compile_fail,E0624
/// use quest_compile::{BoundRegion, FusedRegion, VerifiedFusionOrder};
/// fn publish(source: &BoundRegion, order: VerifiedFusionOrder) {
///     let _ = FusedRegion::from_verified(source, order);
/// }
/// ```
#[derive(Debug, Clone)]
pub struct FusedRegion {
	snapshot_id: FusedSnapshotId,
	source_region_snapshot_id: RegionSnapshotId,
	num_qubits: usize,
	num_bits: usize,
	bindings: BTreeMap<ParameterId, f64>,
	limits: ProgramLimits,
	order: VerifiedFusionOrder,
}

impl FusedRegion {
	pub(in crate::optimize) fn identity(source: &BoundRegion) -> Result<Self> {
		Self::from_verified(source, VerifiedFusionOrder::identity(source)?)
	}

	/// Consume the compiler's private product trace and check the resulting
	/// schedule independently before publishing the very same instructions.
	pub(in crate::optimize) fn publish(
		source: &BoundRegion,
		order: &[OccurrenceId],
		output: Vec<Instruction>,
		products: Products,
		history: Arc<ProvenanceGraph>,
	) -> Result<Self> {
		let dependencies = products.verify(source, order.iter().copied(), &output, &history)?;
		let verified = VerifiedFusionOrder::verify(source, order, output, dependencies, history)?;
		Self::from_verified(source, verified)
	}

	fn from_verified(source: &BoundRegion, order: VerifiedFusionOrder) -> Result<Self> {
		if order.source_snapshot_id() != source.snapshot_id() {
			return Err(Error::InvalidId);
		}
		Ok(Self {
			snapshot_id: fresh_fused_snapshot_id()?,
			source_region_snapshot_id: source.source_snapshot_id(),
			num_qubits: source.num_qubits(),
			num_bits: source.num_bits(),
			bindings: source.binding_storage().clone(),
			limits: source.limits(),
			order,
		})
	}

	#[must_use]
	pub const fn snapshot_id(&self) -> FusedSnapshotId {
		self.snapshot_id
	}
	#[must_use]
	pub const fn source_bound_snapshot_id(&self) -> BoundSnapshotId {
		self.order.source_snapshot_id()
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
		self.order.instructions()
	}
	pub(crate) fn into_operations(self) -> Vec<Operation> {
		self.order.into_operations()
	}
	#[must_use]
	pub fn dependencies(&self) -> &[DependencyEdge] {
		self.order.dependencies()
	}
	#[must_use]
	pub fn provenance(&self) -> &ProvenanceGraph {
		self.order.provenance()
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
		self.order.matrix_bytes()
	}
	#[must_use]
	pub const fn storage_walk_bytes(&self) -> usize {
		self.order.storage_walk_bytes()
	}
	#[must_use]
	pub const fn storage_walk_work(&self) -> usize {
		self.order.storage_walk_work()
	}
	/// Longest dependency path excluding sampling order.
	#[must_use]
	pub fn dependency_depth(&self) -> usize {
		self.order.dependency_depth()
	}
	#[must_use]
	pub fn requires_density_matrix(&self) -> bool {
		self.instructions()
			.iter()
			.any(|i| i.operation().contains_channel())
	}
	#[must_use]
	pub fn stochastic_order(&self) -> Vec<OccurrenceId> {
		self.order.stochastic_order()
	}
	/// Count retained oracle occurrences recursively, including nested conditionals.
	/// # Errors
	/// Rejects query-count overflow.
	pub fn oracle_query_count(&self) -> Result<usize> {
		self.instructions()
			.iter()
			.try_fold(0usize, |total, instruction| {
				total
					.checked_add(instruction.operation().nested_oracle_query_count()?)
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
		let binding_bytes = self
			.bindings
			.len()
			.checked_mul(const { size_of::<(ParameterId, f64)>() + 5 * size_of::<usize>() })
			.ok_or(Error::Budget("fused storage"))?;
		self.order
			.retained_bytes_with(storage)?
			.checked_add(const { size_of::<Self>() - size_of::<VerifiedFusionOrder>() })
			.and_then(|n| n.checked_add(binding_bytes))
			.ok_or(Error::Budget("fused storage"))
	}
}
