//! Structural verification of a proposed fusion order, independent of product generation.
use super::{BoundRegion, BoundSnapshotId, DependencyEdge, QuantumRegionBuilder};
use crate::quantum::{
	Error, Instruction, OccurrenceId, Operation, ProvenanceGraph, Result, RetainedStorage,
	storage::StorageUsage,
};
use std::{collections::BTreeMap, sync::Arc};

/// Checked contraction witness verifying that a fusion order preserves every
/// mandatory dependency edge and collapses only valid contiguous factors.
///
/// This structural check does not establish a product's numerical value.
/// Even a valid witness cannot publish caller-supplied matrices for execution.
///
/// ```compile_fail,E0599
/// use quest_language::quantum::{BoundRegion, VerifiedFusionOrder};
/// fn publish(source: BoundRegion, order: VerifiedFusionOrder) {
///     let _ = source.into_fused(order);
/// }
/// ```
#[derive(Debug, Clone)]
pub struct VerifiedFusionOrder {
	source: BoundSnapshotId,
	instructions: Vec<Instruction>,
	dependencies: Vec<DependencyEdge>,
	provenance: Arc<ProvenanceGraph>,
	storage: StorageUsage,
}

impl VerifiedFusionOrder {
	/// Build and verify a fusion contraction against an immutable `BoundRegion`.
	///
	/// The ordered source IDs identify every factor, including those that
	/// share history after an earlier rewrite. Each product must have fresh
	/// binary rewrite nodes forming a left fold of consecutive factors.
	/// Product targets follow the first use of each wire in the fold.
	/// Identical signed controls remain external until a mismatch embeds
	/// them after the accumulated targets. Numerical checks are separate.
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
		order: &[OccurrenceId],
		instructions: Vec<Instruction>,
		dependencies: Vec<DependencyEdge>,
		provenance: Arc<ProvenanceGraph>,
	) -> Result<Self> {
		let owner = source.provenance.owner();
		if provenance.owner() != owner {
			return Err(Error::InvalidId);
		}
		let mut validator =
			QuantumRegionBuilder::with_limits(source.num_qubits, source.num_bits, source.limits)?;
		validator.records.owner = owner;
		if instructions.len() > source.limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		if dependencies.len() > source.limits.max_dependencies {
			return Err(Error::Budget("dependency count"));
		}
		check_order(&instructions, &dependencies)?;
		for instruction in &instructions {
			provenance.node(instruction.provenance)?;
			if !provenance.owns(instruction.id) {
				return Err(Error::InvalidId);
			}
			validator.validate_bound_operation(&instruction.operation, 0)?;
		}
		let mut staged = validator.records.storage.stage();
		let bytes = source.measure(
			&instructions,
			instructions.capacity(),
			dependencies.capacity(),
			&provenance,
			&mut staged,
		)?;
		let history = provenance.retained_bytes()?;
		let storage = staged.admit(source.limits.max_matrix_bytes)?;
		let metadata = bytes
			.checked_sub(storage.matrix_bytes)
			.and_then(|value| value.checked_sub(history))
			.and_then(|value| value.checked_sub(size_of::<BoundRegion>()))
			.ok_or(Error::Budget("fused region storage"))?;
		if history > source.limits.max_provenance_bytes || !source.limits.fits_metadata(metadata) {
			return Err(Error::Budget("fused region storage"));
		}
		super::publication::check_wire_edges(&instructions, &dependencies)?;
		super::publication::check_contractions(
			source,
			order,
			&instructions,
			&dependencies,
			&provenance,
		)?;
		Ok(Self {
			source: source.snapshot_id,
			instructions,
			dependencies,
			provenance,
			storage,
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
			storage: source.storage,
		})
	}
}

pub(super) fn check_order(
	instructions: &[Instruction],
	dependencies: &[DependencyEdge],
) -> Result<()> {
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
	Ok(())
}

impl VerifiedFusionOrder {
	/// The source checked for structural consistency.
	#[must_use]
	pub const fn source_snapshot_id(&self) -> BoundSnapshotId {
		self.source
	}
	#[must_use]
	pub fn instructions(&self) -> &[Instruction] {
		&self.instructions
	}
	/// Discard occurrence and history metadata, retaining only the operations.
	#[must_use]
	pub fn into_operations(self) -> Vec<Operation> {
		self.instructions.into_iter().map(|i| i.operation).collect()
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
	pub fn stochastic_order(&self) -> Vec<OccurrenceId> {
		self.instructions
			.iter()
			.filter(|instruction| instruction.operation.contains_stochastic())
			.map(|instruction| instruction.id)
			.collect()
	}
	/// Count this witness and its distinct retained payloads in a shared walk.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn retained_bytes_with(&self, storage: &mut RetainedStorage) -> Result<usize> {
		storage.measure(|walk| {
			BoundRegion::schedule_bytes(
				&self.instructions,
				self.instructions.capacity(),
				self.dependencies.capacity(),
				self.provenance(),
				walk,
			)?
			.checked_add(size_of::<Self>())
			.ok_or(Error::Budget("fused storage"))
		})
	}
}
