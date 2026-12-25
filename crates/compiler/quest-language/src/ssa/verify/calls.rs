//! Check call frames for every region and collect backend requirements for the entry.
use crate::{
	diagnostic::ResourceKind,
	semantic::{ErrorKind, SemanticError},
	ssa::{BackendRequirements, BlockId, InstructionKind, Program},
};
use petgraph::{
	algo::toposort,
	graph::{DiGraph, NodeIndex},
	visit::EdgeRef as _,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
struct RegionSummary {
	frames: usize,
	requirements: BackendRequirements,
}

fn region_summary(
	graph: &DiGraph<RegionSummary, bool, usize>,
	index: NodeIndex<usize>,
) -> Result<RegionSummary, SemanticError> {
	graph
		.node_weight(index)
		.copied()
		.ok_or_else(|| SemanticError::invalid("unknown call region"))
}

fn region_summary_mut(
	graph: &mut DiGraph<RegionSummary, bool, usize>,
	index: NodeIndex<usize>,
) -> Result<&mut RegionSummary, SemanticError> {
	graph
		.node_weight_mut(index)
		.ok_or_else(|| SemanticError::invalid("unknown call region"))
}

pub(super) fn verify(
	program: &Program,
	reachable: &BTreeSet<BlockId>,
	limit: usize,
) -> Result<BackendRequirements, SemanticError> {
	// Definitions and call signatures have already checked dense region IDs.
	// Keep every call for cycle and frame checks. Its weight records whether
	// the caller's entry can reach the call site and require the callee's handlers.
	let mut graph = DiGraph::<RegionSummary, bool, usize>::with_capacity(program.regions.len(), 0);
	for region in &program.regions {
		graph.add_node(RegionSummary {
			frames: 0,
			requirements: BackendRequirements {
				payload: false,
				oracle: region.oracle.is_some(),
			},
		});
	}
	for block in &program.blocks {
		let caller = NodeIndex::new(block.region.index());
		let live = reachable.contains(&block.id);
		for instruction in &block.instructions {
			match instruction.kind {
				InstructionKind::Call { region, .. } => {
					graph
						.try_add_edge(caller, NodeIndex::new(region.index()), live)
						.map_err(|_| SemanticError::invalid("unknown call region"))?;
				}
				InstructionKind::Payload { .. } if live => {
					region_summary_mut(&mut graph, caller)?.requirements.payload = true;
				}
				_ => {}
			}
		}
	}
	let order = toposort(&graph, None).map_err(|_| {
		SemanticError::new(ErrorKind::ControlFlow, "recursive calls are unsupported")
	})?;
	for caller in order.into_iter().rev() {
		let mut summary = region_summary(&graph, caller)?;
		for call in graph.edges(caller) {
			let child = region_summary(&graph, call.target())?;
			summary.frames = summary.frames.max(child.frames);
			if *call.weight() {
				summary.requirements.payload |= child.requirements.payload;
				summary.requirements.oracle |= child.requirements.oracle;
			}
		}
		summary.frames = summary
			.frames
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("call depth overflow"))?;
		if summary.frames > limit {
			return Err(SemanticError::limit(
				ResourceKind::CallFrames,
				summary.frames,
				limit,
				"call depth budget exceeded",
			));
		}
		*region_summary_mut(&mut graph, caller)? = summary;
	}
	Ok(region_summary(&graph, NodeIndex::new(program.entry.index()))?.requirements)
}
