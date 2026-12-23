//! Mandatory dependency obligations after occurrence remapping.
use crate::{
	BudgetCategory, BudgetLedger, DependencyEdge, DependencyKind, Error, OccurrenceId, Result,
};
use petgraph::{algo::toposort, graph::DiGraph};
use std::collections::{BTreeMap, BTreeSet};

/// Conservatively admit a candidate's mandatory ordering projection.
///
/// Deleted endpoints and contractions across mandatory paths are rejected;
/// callers may later add a proved path-preserving projection instead.
/// # Errors
/// Rejects missing typed mandatory edges, endpoint deletion, cycles, or budget exhaustion.
pub fn validate_mandatory_projection(
	source: &[DependencyEdge],
	mapping: &[(OccurrenceId, Option<OccurrenceId>)],
	candidate: &[DependencyEdge],
	ledger: &BudgetLedger,
) -> Result<()> {
	let items = source
		.len()
		.checked_add(mapping.len())
		.and_then(|n| n.checked_add(candidate.len()))
		.ok_or(Error::Budget("dependency projection"))?;
	let work = items
		.checked_mul(16)
		.ok_or(Error::Budget("dependency projection work"))?;
	let bytes = items
		.checked_mul(128)
		.ok_or(Error::Budget("dependency projection storage"))?;
	let _allowance = ledger.reserve(
		BudgetCategory::Verification,
		u64::try_from(work).map_err(|_| Error::Budget("dependency projection work"))?,
		u64::try_from(bytes).map_err(|_| Error::Budget("dependency projection storage"))?,
	)?;
	let mut mapped = BTreeMap::new();
	for (original, current) in mapping {
		if mapped.insert(*original, *current).is_some() {
			return Err(Error::InvalidId);
		}
	}
	let mut retained = BTreeSet::new();
	// Parallel edges can carry distinct reasons for the same ordering.
	// Keep the typed obligations independent of the cycle check.
	let mut graph = DiGraph::<(), (), usize>::with_capacity(0, candidate.len());
	let mut nodes = BTreeMap::new();
	let mut node = |id, graph: &mut DiGraph<(), (), usize>| {
		*nodes.entry(id).or_insert_with(|| graph.add_node(()))
	};
	for edge in candidate
		.iter()
		.filter(|edge| edge.kind != DependencyKind::Quantum)
	{
		if edge.before == edge.after {
			return Err(Error::Cycle);
		}
		retained.insert((edge.before, edge.after, dependency_rank(edge.kind)));
		let before = node(edge.before, &mut graph);
		let after = node(edge.after, &mut graph);
		graph.add_edge(before, after, ());
	}
	for edge in source
		.iter()
		.filter(|edge| edge.kind != DependencyKind::Quantum)
	{
		let Some(Some(before)) = mapped.get(&edge.before).copied() else {
			return Err(Error::Unsupported("deleted mandatory dependency"));
		};
		let Some(Some(after)) = mapped.get(&edge.after).copied() else {
			return Err(Error::Unsupported("deleted mandatory dependency"));
		};
		if before == after || !retained.contains(&(before, after, dependency_rank(edge.kind))) {
			return Err(Error::Unsupported("lost mandatory dependency"));
		}
	}
	toposort(&graph, None).map(|_| ()).map_err(|_| Error::Cycle)
}
const fn dependency_rank(kind: DependencyKind) -> u8 {
	match kind {
		DependencyKind::Quantum => 0,
		DependencyKind::Classical => 1,
		DependencyKind::Stochastic => 2,
		DependencyKind::Explicit => 3,
	}
}
