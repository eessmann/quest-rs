//! Independent checks on proposed finite publications (ADR 0002).
use super::{BoundRegion, DependencyEdge, DependencyKind};
use crate::quantum::{
	BoundGate, Error, Instruction, OccurrenceId, Operation, ProvenanceGraph, ProvenanceNode, Result,
};
use std::collections::{BTreeMap, BTreeSet};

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

struct Position {
	index: usize,
	output: OccurrenceId,
}

/// Read products from the last committed rewrite back to the source.
/// A binary node consumes the right factor, then continues with the left
/// child. A provenance ID alone cannot distinguish two outputs of one rewrite.
pub(super) fn check_contractions(
	source: &BoundRegion,
	order: &[OccurrenceId],
	output: &[Instruction],
	dependencies: &[DependencyEdge],
	history: &ProvenanceGraph,
) -> Result<()> {
	if order.len() != source.instructions().len() {
		return Err(Error::InvalidId);
	}
	let mut inputs: BTreeMap<_, _> = source.instructions().iter().map(|i| (i.id, i)).collect();
	let mut positions = BTreeMap::new();
	let mut factors = order.iter().enumerate().rev();
	let mut next = history.node_count();
	let base = source.provenance().node_count();
	for instruction in output.iter().rev() {
		let mut consume = || {
			let (index, id) = factors.next().ok_or(Error::InvalidId)?;
			let input = inputs.remove(id).ok_or(Error::InvalidId)?;
			positions.insert(
				*id,
				Position {
					index,
					output: instruction.id,
				},
			);
			Ok::<_, Error>(input)
		};
		let mut node = instruction.provenance;
		if node.index() < base {
			if consume()? != instruction {
				return Err(Error::Unsupported("fusion changed surviving instruction"));
			}
			continue;
		}
		let Operation::Numerical { controls, .. } = &instruction.operation else {
			return Err(Error::InvalidId);
		};
		let mut wires = BTreeSet::new();
		let mut factor = || {
			let input = consume()?;
			if !matches!(
				input.operation,
				Operation::Gate { .. } | Operation::Numerical { .. }
			) || (!controls.is_empty()
				&& controls.as_ref() != input.operation.operands().controls())
			{
				return Err(Error::InvalidId);
			}
			wires.extend(input.operation.qubits());
			Ok(input)
		};
		while node.index() >= base {
			next = next.checked_sub(1).ok_or(Error::InvalidId)?;
			let ProvenanceNode::Rewrite([left, right]) = history.node(node)? else {
				return Err(Error::InvalidId);
			};
			if node.index() != next || factor()?.provenance != *right {
				return Err(Error::InvalidId);
			}
			node = *left;
		}
		let first = factor()?;
		if first.provenance != node
			|| first.source != instruction.source
			|| !instruction.angle_targets.is_empty()
			|| (instruction.id != first.id
				&& instruction.id.index() < source.provenance().next_occurrence())
			|| !instruction.operation.qubits().all(|q| wires.remove(&q))
			|| !wires.is_empty()
		{
			return Err(Error::InvalidId);
		}
	}
	if !inputs.is_empty() || next != base {
		return Err(Error::InvalidId);
	}
	check_factor_order(source.instructions(), &positions)?;
	let retained: BTreeSet<_> = dependencies
		.iter()
		.filter(|e| e.kind != DependencyKind::Quantum)
		.map(|e| (e.before, e.after, e.kind))
		.collect();
	for edge in source
		.dependencies()
		.iter()
		.filter(|e| e.kind != DependencyKind::Quantum)
	{
		let before = positions.get(&edge.before).ok_or(Error::InvalidId)?;
		let after = positions.get(&edge.after).ok_or(Error::InvalidId)?;
		if before.output == after.output
			&& before.index < after.index
			&& edge.kind == DependencyKind::Explicit
		{
			continue;
		}
		if !retained.contains(&(before.output, after.output, edge.kind)) {
			return Err(Error::Unsupported("lost mandatory dependency"));
		}
	}
	Ok(())
}

/// Insert factors in source order into a list sorted by output position.
/// The suffix crossed on each insertion is exactly the set of inverted pairs,
/// including those separated by a deleted factor or an intervening gate.
fn check_factor_order(
	source: &[Instruction],
	positions: &BTreeMap<OccurrenceId, Position>,
) -> Result<()> {
	let mut seen: Vec<(usize, &Operation)> = Vec::new();
	seen.try_reserve_exact(positions.len())
		.map_err(|_| Error::Budget("fusion order"))?;
	for instruction in source {
		let position = positions
			.get(&instruction.id)
			.ok_or(Error::InvalidId)?
			.index;
		let mut insertion = seen.len();
		for &(previous, op) in seen.iter().rev() {
			if previous < position {
				break;
			}
			if !matches!(op, Operation::Gate { .. } | Operation::GlobalPhase { .. })
				|| !matches!(
					instruction.operation,
					Operation::Gate { .. } | Operation::GlobalPhase { .. }
				)
				|| !commute(op, &instruction.operation)
			{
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
