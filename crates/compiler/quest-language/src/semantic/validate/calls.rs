//! Include every source call in recursion and frame checks, even before pruning.
use crate::{
	diagnostic::ResourceKind,
	semantic::draft::{InstructionKind, Program},
	semantic::{ErrorKind, SemanticError},
};
use petgraph::{
	algo::toposort,
	graph::{DiGraph, NodeIndex},
};

pub(super) fn verify(program: &Program, limit: usize) -> Result<(), SemanticError> {
	let mut graph = DiGraph::<usize, (), usize>::with_capacity(program.regions.len(), 0);
	for _ in &program.regions {
		graph.add_node(0);
	}
	for block in &program.blocks {
		let caller = NodeIndex::new(block.region.index());
		for instruction in &block.instructions {
			if let InstructionKind::Call { region, .. } = instruction.kind {
				graph
					.try_add_edge(caller, NodeIndex::new(region.index()), ())
					.map_err(|_| SemanticError::invalid("unknown call region"))?;
			}
		}
	}
	let order = toposort(&graph, None).map_err(|_| {
		SemanticError::new(ErrorKind::ControlFlow, "recursive calls are unsupported")
	})?;
	for caller in order.into_iter().rev() {
		let frames = graph
			.neighbors(caller)
			.filter_map(|child| graph.node_weight(child))
			.max()
			.copied()
			.unwrap_or(0)
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("call depth overflow"))?;
		if frames > limit {
			return Err(SemanticError::limit(
				ResourceKind::CallFrames,
				frames,
				limit,
				"call depth budget exceeded",
			));
		}
		*graph
			.node_weight_mut(caller)
			.ok_or_else(|| SemanticError::invalid("unknown call region"))? = frames;
	}
	Ok(())
}
