//! Physical depth on an admitted finite schedule.
use super::{DependencyEdge, DependencyKind};
use crate::quantum::{Error, Instruction, OccurrenceId, Result};
use std::collections::BTreeMap;

/// Return the longest path length and the largest number of selected operations
/// on any path.
///
/// Supply one `(occurrence, selected)` pair per operation in replay
/// order, with the complete set of dependencies for that order. Wire, classical
/// and explicit dependencies propagate both depths through unselected operations.
/// Sampling order alone contributes to neither depth.
///
/// The caller is responsible for completeness. This calculation cannot detect
/// omitted dependencies or establish that a graph represents a particular circuit.
///
/// # Errors
/// Rejects duplicate or mixed-owner occurrences, unknown edge endpoints and
/// any edge (including a sampling edge) that fails to point forward.
pub fn dependency_depths(
	operations: &[(OccurrenceId, bool)],
	dependencies: &[DependencyEdge],
) -> Result<(usize, usize)> {
	let mut positions = BTreeMap::new();
	let owner = operations.first().map(|(id, _)| id.owner);
	for (position, &(id, _)) in operations.iter().enumerate() {
		if Some(id.owner) != owner || positions.insert(id, position).is_some() {
			return Err(Error::InvalidId);
		}
	}
	let mut incoming = vec![Vec::new(); operations.len()];
	for edge in dependencies {
		let before = positions.get(&edge.before).ok_or(Error::InvalidId)?;
		let after = positions.get(&edge.after).ok_or(Error::InvalidId)?;
		if before >= after {
			return Err(Error::Cycle);
		}
		incoming.get_mut(*after).ok_or(Error::InvalidId)?.push(edge);
	}
	drop(positions);
	Ok(schedule_depths(operations.iter().zip(incoming).map(
		|(&(id, selected), edges)| {
			(
				id,
				selected,
				edges.into_iter().map(|edge| (edge.before, edge.kind)),
			)
		},
	)))
}

/// The two longest paths may have different predecessors. A sampling edge
/// orders replay only, even when another edge joins the same operations.
pub(super) fn schedule_depths<I>(
	schedule: impl Iterator<Item = (OccurrenceId, bool, I)>,
) -> (usize, usize)
where
	I: Iterator<Item = (OccurrenceId, DependencyKind)>,
{
	let mut depths = BTreeMap::new();
	let mut maximum = (0, 0);
	for (id, selected, incoming) in schedule {
		let (all, subset) = incoming
			.filter(|(_, kind)| *kind != DependencyKind::Stochastic)
			.filter_map(|(before, _)| depths.get(&before).copied())
			.fold((0usize, 0usize), |(a, b), (x, y)| (a.max(x), b.max(y)));
		// Both lengths are bounded by the admitted operation count.
		let all = all.saturating_add(1);
		let subset = subset.saturating_add(usize::from(selected));
		depths.insert(id, (all, subset));
		maximum = (maximum.0.max(all), maximum.1.max(subset));
	}
	maximum
}

pub(super) fn instruction_depths(
	instructions: &[Instruction],
	dependencies: &[DependencyEdge],
	selected: impl Fn(&Instruction) -> bool,
) -> (usize, usize) {
	let mut incoming: BTreeMap<_, Vec<_>> = BTreeMap::new();
	for edge in dependencies {
		incoming.entry(edge.after).or_default().push(edge);
	}
	schedule_depths(instructions.iter().map(|instruction| {
		let edges = incoming
			.get(&instruction.id)
			.into_iter()
			.flatten()
			.map(|edge| (edge.before, edge.kind));
		(instruction.id, selected(instruction), edges)
	}))
}
