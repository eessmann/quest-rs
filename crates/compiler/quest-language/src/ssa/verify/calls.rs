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
					graph
						.node_weight_mut(caller)
						.ok_or_else(|| SemanticError::invalid("unknown call region"))?
						.requirements
						.payload = true;
				}
				_ => {}
			}
		}
	}
	let order = toposort(&graph, None).map_err(|_| {
		SemanticError::new(ErrorKind::ControlFlow, "recursive calls are unsupported")
	})?;
	for caller in order.into_iter().rev() {
		let mut summary = *graph
			.node_weight(caller)
			.ok_or_else(|| SemanticError::invalid("unknown call region"))?;
		for call in graph.edges(caller) {
			let child = *graph
				.node_weight(call.target())
				.ok_or_else(|| SemanticError::invalid("unknown call region"))?;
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
		*graph
			.node_weight_mut(caller)
			.ok_or_else(|| SemanticError::invalid("unknown call region"))? = summary;
	}
	Ok(graph
		.node_weight(NodeIndex::new(program.entry.index()))
		.ok_or_else(|| SemanticError::invalid("unknown entry region"))?
		.requirements)
}
