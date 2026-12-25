//! Mandatory dependency obligations after occurrence remapping.
use crate::{
	BudgetCategory, BudgetLedger, DependencyEdge, DependencyKind, Error, OccurrenceId, Result,
};
use petgraph::{
	algo::toposort,
	graph::{DiGraph, Edge, Node, NodeIndex},
};
use std::{
	collections::{BTreeMap, BTreeSet},
	mem::size_of,
};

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
	let mandatory_count = candidate
		.iter()
		.filter(|edge| edge.kind != DependencyKind::Quantum)
		.count();
	let items = source
		.len()
		.checked_add(mapping.len())
		.and_then(|n| n.checked_add(candidate.len()))
		.ok_or(Error::Budget("dependency projection"))?;
	let work = items
		.checked_mul(16)
		.ok_or(Error::Budget("dependency projection work"))?;
	let bytes = projection_storage_bytes(mapping.len(), mandatory_count)?;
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
	let mut cycle_edges = BTreeSet::new();
	// Parallel edges can carry distinct reasons for the same ordering.
	// Keep the typed obligations independent of the deduplicated cycle check.
	let max_nodes = mandatory_count
		.checked_mul(2)
		.ok_or(Error::Budget("dependency projection storage"))?;
	let mut graph = DiGraph::<(), (), usize>::with_capacity(max_nodes, mandatory_count);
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
		if cycle_edges.insert((edge.before, edge.after)) {
			let before = node(edge.before, &mut graph);
			let after = node(edge.after, &mut graph);
			graph.add_edge(before, after, ());
		}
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

fn projection_storage_bytes(mapping_len: usize, mandatory_count: usize) -> Result<usize> {
	const BTREE_OVERHEAD: usize = 5 * size_of::<usize>();
	let overflow = || Error::Budget("dependency projection storage");
	let mapped = mapping_len
		.checked_mul(const { size_of::<(OccurrenceId, Option<OccurrenceId>)>() + BTREE_OVERHEAD })
		.ok_or_else(overflow)?;
	let retained = mandatory_count
		.checked_mul(const { size_of::<(OccurrenceId, OccurrenceId, u8)>() + BTREE_OVERHEAD })
		.ok_or_else(overflow)?;
	let cycle_edges = mandatory_count
		.checked_mul(const { size_of::<(OccurrenceId, OccurrenceId)>() + BTREE_OVERHEAD })
		.ok_or_else(overflow)?;
	let max_nodes = mandatory_count.checked_mul(2).ok_or_else(overflow)?;
	let nodes = max_nodes
		.checked_mul(const { size_of::<(OccurrenceId, NodeIndex<usize>)>() + BTREE_OVERHEAD })
		.ok_or_else(overflow)?;
	let graph_nodes = max_nodes
		.checked_mul(size_of::<Node<(), usize>>())
		.ok_or_else(overflow)?;
	let graph_edges = mandatory_count
		.checked_mul(size_of::<Edge<(), usize>>())
		.ok_or_else(overflow)?;
	// toposort allocates discovered/finished bitsets plus finish_stack (|V|) and
	// dfs.stack (<= |V| + |E|) via Vec::new(), so charge 2x for growth doubling.
	let toposort_stacks = max_nodes
		.checked_mul(2)
		.and_then(|n| n.checked_add(mandatory_count))
		.and_then(|n| n.checked_mul(2))
		.and_then(|n| n.checked_mul(size_of::<NodeIndex<usize>>()))
		.ok_or_else(overflow)?;
	let toposort_bitsets = max_nodes
		.div_ceil(8)
		.checked_add(size_of::<usize>())
		.and_then(|n| n.checked_mul(2))
		.ok_or_else(overflow)?;
	mapped
		.checked_add(retained)
		.and_then(|n| n.checked_add(cycle_edges))
		.and_then(|n| n.checked_add(nodes))
		.and_then(|n| n.checked_add(graph_nodes))
		.and_then(|n| n.checked_add(graph_edges))
		.and_then(|n| n.checked_add(toposort_stacks))
		.and_then(|n| n.checked_add(toposort_bitsets))
		.ok_or_else(overflow)
}

const fn dependency_rank(kind: DependencyKind) -> u8 {
	match kind {
		DependencyKind::Quantum => 0,
		DependencyKind::Classical => 1,
		DependencyKind::Stochastic => 2,
		DependencyKind::Explicit => 3,
	}
}
