//! Include every source call in recursion and frame checks, even before pruning.
use super::gates::RequiresUnitary;
use crate::{
	diagnostic::ResourceKind,
	semantic::draft::{InstructionKind, Program},
	semantic::{ErrorKind, SemanticError},
};
use petgraph::{
	algo::toposort,
	graph::{DiGraph, NodeIndex},
};
use std::collections::BTreeMap;

pub(super) struct CallGraph {
	graph: DiGraph<usize, (), usize>,
	order: Vec<NodeIndex<usize>>,
}

pub(super) fn verify(program: &Program, limit: usize) -> Result<CallGraph, SemanticError> {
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
	for &caller in order.iter().rev() {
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
	Ok(CallGraph { graph, order })
}

impl CallGraph {
	/// Propagate exactness from callers to every capture in a wrapper.
	/// One witness per definition suffices even for a shared call graph.
	pub(super) fn exact_captures(
		self,
		program: &Program,
		mut required: BTreeMap<usize, RequiresUnitary>,
		imports: &[crate::semantic::compile::Import],
	) -> BTreeMap<usize, RequiresUnitary> {
		let mut captures = BTreeMap::new();
		for caller in self.order {
			let Some(&requirement) = required.get(&caller.index()) else {
				continue;
			};
			if let Some(capture) = program
				.regions
				.get(caller.index())
				.and_then(|r| r.oracle.as_ref())
			{
				captures.entry(capture.index()).or_insert(requirement);
			}
			for child in self.graph.neighbors(caller) {
				required.entry(child.index()).or_insert(requirement);
			}
		}
		for import in imports {
			if let Some(&requirement) = required.get(&import.region.index()) {
				captures.insert(import.capture, requirement);
			}
		}
		captures
	}
}
