//! Check all call paths bottom-up. Collect backend requirements in one
//! traversal from the entry instead of copying sets through every caller.
use super::{BlockId, Program, SemanticError, Summary, instruction};
use crate::{
	diagnostic::ResourceKind,
	semantic::ErrorKind,
	ssa::{
		BackendRequirements, CallArgument, GateModifier, Instruction, InstructionKind as K,
		Terminator, Type,
	},
};
use petgraph::{
	algo::toposort,
	graph::{DiGraph, NodeIndex},
	visit::EdgeRef as _,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Default)]
struct Effects {
	frames: usize,
	ordered: bool,
	oracle: bool,
}

struct Site<'a> {
	item: &'a Instruction,
	reachable: bool,
}

pub(super) fn verify(
	program: &Program,
	reachable: &BTreeSet<BlockId>,
	limit: usize,
) -> Result<Summary, SemanticError> {
	let mut graph = DiGraph::<Effects, Site<'_>, usize>::with_capacity(program.regions.len(), 0);
	for region in &program.regions {
		graph.add_node(Effects {
			oracle: region.oracle.is_some(),
			..Effects::default()
		});
	}
	for block in &program.blocks {
		let caller = NodeIndex::new(block.region.index());
		let live = reachable.contains(&block.id);
		// End returns no value. In a non-void region this makes the
		// call itself fallible even if the block has no instructions.
		let mut ordered = matches!(block.terminator, Some(Terminator::End { .. }))
			&& program
				.regions
				.get(block.region.index())
				.ok_or_else(|| SemanticError::invalid("missing caller"))?
				.result
				!= Type::Void;
		for item in &block.instructions {
			if let K::Call { region, .. } = item.kind {
				graph
					.try_add_edge(
						caller,
						NodeIndex::new(region.index()),
						Site {
							item,
							reachable: live,
						},
					)
					.map_err(|_| SemanticError::invalid("missing call destination"))?;
			} else {
				let required = instruction::ordered(&item.kind);
				if required != item.order.is_some() {
					return Err(
						SemanticError::invalid("missing or unexpected order token").at(item.span)
					);
				}
				ordered |= required;
			}
		}
		graph
			.node_weight_mut(caller)
			.ok_or_else(|| SemanticError::invalid("missing caller"))?
			.ordered |= ordered;
	}
	let order = toposort(&graph, None).map_err(|_| {
		SemanticError::new(ErrorKind::ControlFlow, "recursive calls are unsupported")
	})?;
	for caller in order.into_iter().rev() {
		let mut effects = *graph
			.node_weight(caller)
			.ok_or_else(|| SemanticError::invalid("missing caller"))?;
		for edge in graph.edges(caller) {
			let child = graph
				.node_weight(edge.target())
				.ok_or_else(|| SemanticError::invalid("missing callee"))?;
			let item = edge.weight().item;
			let K::Call {
				arguments,
				modifiers,
				..
			} = &item.kind
			else {
				return Err(SemanticError::invalid("missing call"));
			};
			// A buffered oracle can reject an exact inverse or negative
			// power even when its own body is empty. Adjoint is supported.
			effects.oracle |= child.oracle;
			let ordered = child.ordered
				|| (child.oracle
					&& modifiers
						.iter()
						.any(|m| matches!(m, GateModifier::Inverse | GateModifier::Power(_))))
				|| arguments
					.iter()
					.any(|arg| matches!(arg, CallArgument::Reference { .. }));
			if ordered != item.order.is_some() {
				return Err(
					SemanticError::invalid("missing or unexpected call order token").at(item.span),
				);
			}
			effects.ordered |= ordered;
			effects.frames = effects.frames.max(child.frames);
		}
		effects.frames = effects
			.frames
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("call depth overflow"))?;
		if effects.frames > limit {
			return Err(SemanticError::limit(
				ResourceKind::CallFrames,
				effects.frames,
				limit,
				"call depth budget exceeded",
			));
		}
		*graph
			.node_weight_mut(caller)
			.ok_or_else(|| SemanticError::invalid("missing caller"))? = effects;
	}
	Ok(requirements(program, reachable, &graph))
}

fn requirements(
	program: &Program,
	reachable: &BTreeSet<BlockId>,
	graph: &DiGraph<Effects, Site<'_>, usize>,
) -> Summary {
	let mut pending = vec![NodeIndex::new(program.entry.index())];
	let mut live = BTreeSet::new();
	let mut oracles = BTreeSet::new();
	while let Some(id) = pending.pop() {
		if live.insert(id.index()) {
			if let Some(oracle) = program
				.regions
				.get(id.index())
				.and_then(|region| region.oracle.as_ref())
			{
				oracles.insert(oracle.index());
			}
			pending.extend(
				graph
					.edges(id)
					.filter(|edge| edge.weight().reachable)
					.map(|edge| edge.target()),
			);
		}
	}
	let mut payloads = BTreeSet::new();
	let mut reset = false;
	for block in &program.blocks {
		if live.contains(&block.region.index()) && reachable.contains(&block.id) {
			for item in &block.instructions {
				match item.kind {
					K::Payload { capture } => {
						payloads.insert(capture);
					}
					K::Reset => reset = true,
					_ => {}
				}
			}
		}
	}
	Summary {
		requirements: BackendRequirements {
			payload: !payloads.is_empty(),
			oracle: !oracles.is_empty(),
		},
		reachable_payloads: payloads,
		reachable_oracles: oracles,
		reachable_reset: reset,
	}
}
