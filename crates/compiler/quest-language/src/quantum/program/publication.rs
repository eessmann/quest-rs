//! Independent checks on proposed finite publications (ADR 0002).
use super::{DependencyEdge, DependencyKind};
use crate::quantum::{BoundGate, Error, Instruction, OccurrenceId, Operation, Result};
use std::collections::BTreeMap;

/// Walk backwards from each wire's final use. The supplied graph must contain
/// one quantum edge per hazard, even if several wires have the same endpoints.
pub(super) fn check_wire_edges(
	instructions: &[Instruction],
	dependencies: &[DependencyEdge],
) -> Result<()> {
	let mut available = BTreeMap::new();
	for edge in dependencies {
		if edge.kind == DependencyKind::Quantum {
			let count = available.entry((edge.before, edge.after)).or_insert(0usize);
			*count = count.saturating_add(1);
		}
	}
	let mut next = BTreeMap::new();
	for instruction in instructions.iter().rev() {
		for wire in instruction.operation.qubits() {
			if let Some(after) = next.insert(wire, instruction.id) {
				let count = available
					.get_mut(&(instruction.id, after))
					.filter(|n| **n != 0)
					.ok_or(Error::Unsupported("missing quantum dependency"))?;
				*count = count.saturating_sub(1);
			}
		}
	}
	Ok(())
}

/// Insert survivors in source order into a list sorted by output position.
/// The suffix crossed on each insertion is exactly the set of inverted pairs,
/// including those separated by a deleted factor or an intervening gate.
pub(super) fn check_survivors(
	source: &[Instruction],
	positions: &BTreeMap<OccurrenceId, usize>,
) -> Result<()> {
	let mut seen: Vec<(usize, &Operation)> = Vec::new();
	seen.try_reserve_exact(positions.len())
		.map_err(|_| Error::Budget("fusion order"))?;
	for instruction in source {
		let Some(&position) = positions.get(&instruction.id) else {
			continue;
		};
		let mut insertion = seen.len();
		for &(previous, op) in seen.iter().rev() {
			if previous < position {
				break;
			}
			if !commute(op, &instruction.operation) {
				return Err(Error::Unsupported(
					"fusion reversed noncommuting operations",
				));
			}
			insertion = insertion.saturating_sub(1);
		}
		seen.insert(insertion, (position, &instruction.operation));
	}
	Ok(())
}

/// Only exact identities justify an inversion. In particular, anticommutation
/// would change the phase, even when the two operations have no controls.
fn commute(a: &Operation, b: &Operation) -> bool {
	if !a.qubits().any(|q| b.qubits().any(|r| q == r)) {
		return true;
	}
	let (Some(first), Some(second)) = (class(a), class(b)) else {
		return false;
	};
	if first == CommutationClass::Identity
		|| second == CommutationClass::Identity
		|| (first == CommutationClass::Diagonal && second == CommutationClass::Diagonal)
	{
		return true;
	}

	// If neither gate changes the other's predicate, each control sector
	// can be considered separately. Opposite predicates never both fire.
	let (left, right) = (a.operands(), b.operands());
	if left
		.controls()
		.iter()
		.any(|c| right.targets().contains(&c.qubit()))
		|| right
			.controls()
			.iter()
			.any(|c| left.targets().contains(&c.qubit()))
	{
		return false;
	}
	!left.targets().iter().any(|q| right.targets().contains(q))
		|| (left.targets() == right.targets() && first == second)
		|| left.controls().iter().any(|c| {
			right
				.controls()
				.iter()
				.any(|d| c.qubit() == d.qubit() && c.state() != d.state())
		})
}

/// Members of one class commute on identical ordered targets. Retain the
/// whole gate for other actions so that distinct rotations stay distinct.
#[derive(PartialEq)]
enum CommutationClass<'a> {
	Identity,
	Diagonal,
	AboutX,
	AboutY,
	Other(&'a BoundGate),
}

const fn class(operation: &Operation) -> Option<CommutationClass<'_>> {
	use BoundGate as G;
	match operation {
		Operation::GlobalPhase { .. } => Some(CommutationClass::Diagonal),
		Operation::Gate { gate, .. } => Some(match gate {
			G::Id => CommutationClass::Identity,
			G::Z | G::Rz(_) | G::S | G::Sdg | G::T | G::Tdg | G::Phase(_) => {
				CommutationClass::Diagonal
			}
			G::X | G::Rx(_) | G::Sx | G::Sxdg => CommutationClass::AboutX,
			G::Y | G::Ry(_) => CommutationClass::AboutY,
			_ => CommutationClass::Other(gate),
		}),
		_ => None,
	}
}
