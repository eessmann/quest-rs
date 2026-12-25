//! Read-only finalized execution plan for a bound quantum region.
use super::{BoundRegion, BoundSnapshotId, DependencyEdge, ProgramLimits, RegionSnapshotId};
use crate::{
	angle::ParameterId,
	quantum::{Error, Instruction, OccurrenceId, Operation, ProvenanceGraph, Result},
};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct RegionPlan(pub(super) BoundRegion);
impl RegionPlan {
	/// Return the specialized finite capability for import into the common Program lifecycle.
	#[must_use]
	pub fn into_region(self) -> BoundRegion {
		self.0
	}

	#[must_use]
	pub const fn snapshot_id(&self) -> BoundSnapshotId {
		self.0.snapshot_id
	}
	#[must_use]
	pub const fn source_snapshot_id(&self) -> RegionSnapshotId {
		self.0.source_snapshot_id
	}
	#[must_use]
	pub fn dependencies(&self) -> &[DependencyEdge] {
		&self.0.dependencies
	}
	#[must_use]
	pub fn provenance(&self) -> &ProvenanceGraph {
		self.0.provenance()
	}
	/// Count retained oracle occurrences recursively, including each outer call.
	/// # Errors
	/// Rejects query-count overflow.
	pub fn oracle_query_count(&self) -> Result<usize> {
		self.instructions()
			.iter()
			.try_fold(0usize, |total, instruction| {
				let count = match instruction.operation() {
					Operation::Oracle { fragment, .. } => fragment.query_count(),
					_ => 0,
				};
				total
					.checked_add(count)
					.ok_or(Error::Budget("oracle queries"))
			})
	}

	#[must_use]
	pub fn dependency_depth(&self) -> usize {
		self.0.dependency_depth()
	}
	/// Longest dependency path and largest number of selected instructions
	/// on any path. Unselected instructions still carry every dependency.
	#[must_use]
	pub fn dependency_depths_by(&self, selected: impl Fn(&Instruction) -> bool) -> (usize, usize) {
		self.0.dependency_depths_by(selected)
	}
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.0.num_qubits
	}
	#[must_use]
	pub const fn num_bits(&self) -> usize {
		self.0.num_bits
	}
	#[must_use]
	pub fn instructions(&self) -> &[Instruction] {
		&self.0.instructions
	}
	#[must_use]
	pub const fn bindings(&self) -> &BTreeMap<ParameterId, f64> {
		&self.0.bindings
	}
	#[must_use]
	pub const fn limits(&self) -> ProgramLimits {
		self.0.limits
	}
	#[must_use]
	pub fn requires_density_matrix(&self) -> bool {
		self.0
			.instructions
			.iter()
			.any(|i| matches!(i.operation, Operation::Channel { .. }))
	}
	#[must_use]
	pub fn stochastic_order(&self) -> Vec<OccurrenceId> {
		self.0
			.instructions
			.iter()
			.filter(|i| {
				matches!(
					i.operation,
					Operation::Measure { .. } | Operation::Reset { .. } | Operation::Channel { .. }
				)
			})
			.map(|i| i.id)
			.collect()
	}
}

#[cfg(test)]
mod plan_order_tests {
	use super::super::QuantumRegionBuilder;
	use crate::{
		angle::Angle,
		quantum::{Error, Gate},
	};
	use googletest::{Result, prelude::*};

	#[gtest]
	fn plan_rejects_reordered_mandatory_edge() -> Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let qubit = builder.qubit(0)?;
		builder.gate(Gate::H, &[qubit], &[])?;
		builder.gate(Gate::X, &[qubit], &[])?;
		let mut bound = builder.finish()?.bind(&[])?;
		bound.instructions.swap(0, 1);
		expect_true!(matches!(bound.plan(), Err(Error::Cycle)));
		Ok(())
	}

	#[gtest]
	fn distinct_parameter_bindings_have_distinct_bound_snapshots() -> Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let parameter = builder.parameter("theta")?;
		builder.gate(
			Gate::Rz(Angle::parameter(parameter)?),
			&[builder.qubit(0)?],
			&[],
		)?;
		let source = builder.finish()?;
		let zero = source.clone().bind(&[(parameter, 0.0)])?;
		let pi = source.bind(&[(parameter, std::f64::consts::PI)])?;
		expect_eq!(zero.source_snapshot_id(), pi.source_snapshot_id());
		expect_ne!(zero.snapshot_id(), pi.snapshot_id());
		let clone = zero.clone();
		expect_eq!(zero.snapshot_id(), clone.snapshot_id());
		let _plan = clone.plan()?;
		Ok(())
	}
}
