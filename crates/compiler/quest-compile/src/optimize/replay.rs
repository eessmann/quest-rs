//! Validate all instructions and ordering obligations rebuilt from a binding.
use crate::{BoundRegion, Operation};
use std::sync::Arc;

pub(super) fn matches_binding(rebound: &BoundRegion, actual: &BoundRegion) -> bool {
	Arc::ptr_eq(rebound.provenance_arc(), actual.provenance_arc())
		&& rebound.dependencies() == actual.dependencies()
		&& rebound.instructions().len() == actual.instructions().len()
		&& rebound
			.instructions()
			.iter()
			.zip(actual.instructions())
			.all(|(a, b)| {
				a.id() == b.id()
					&& a.provenance() == b.provenance()
					&& a.source() == b.source()
					&& a.angle_targets() == b.angle_targets()
					&& same_operation(a.operation(), b.operation())
			})
}

// Binding clones immutable payload handles. Checking their identities avoids
// re-reading dense matrices or expanding a shared oracle body.
fn same_operation(a: &Operation, b: &Operation) -> bool {
	if a.operands().targets() != b.operands().targets()
		|| a.operands().controls() != b.operands().controls()
	{
		return false;
	}
	match (a, b) {
		(Operation::Gate { gate: x, .. }, Operation::Gate { gate: y, .. }) => {
			x.kind() == y.kind()
				&& x.parameters()
					.map(f64::to_bits)
					.eq(y.parameters().map(f64::to_bits))
		}
		(Operation::GlobalPhase { radians: x, .. }, Operation::GlobalPhase { radians: y, .. }) => {
			x.to_bits() == y.to_bits()
		}
		(Operation::Numerical { matrix: x, .. }, Operation::Numerical { matrix: y, .. }) => {
			x.storage() == y.storage() && x.evidence_identity() == y.evidence_identity()
		}
		(Operation::Oracle { fragment: x, .. }, Operation::Oracle { fragment: y, .. }) => {
			x.shares_storage_with(y) && x.is_adjoint() == y.is_adjoint()
		}
		(Operation::Measure { bit: x, .. }, Operation::Measure { bit: y, .. }) => x == y,
		(Operation::Reset { .. }, Operation::Reset { .. })
		| (Operation::Barrier { .. }, Operation::Barrier { .. }) => true,
		(Operation::Channel { kraus: x, .. }, Operation::Channel { kraus: y, .. }) => {
			Arc::ptr_eq(x, y)
		}
		(
			Operation::Conditional {
				bit: left_bit,
				expected: left_value,
				operation: left_body,
			},
			Operation::Conditional {
				bit: right_bit,
				expected: right_value,
				operation: right_body,
			},
		) => {
			left_bit == right_bit
				&& left_value == right_value
				&& same_operation(left_body, right_body)
		}
		_ => false,
	}
}
