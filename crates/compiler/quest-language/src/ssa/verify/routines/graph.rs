//! Check calls in every definition. The declared kinds and both arm
//! signatures were checked locally. Acyclicity makes those proofs transitive.
use super::coherent::LocalRoutines;
use crate::{
	diagnostic::ResourceKind,
	semantic::{ErrorKind, SemanticError, retained::sum},
	ssa::{
		BlockId, CoherentOperation, InstructionKind as K, PowerFactor, Repetition, RoutineBody,
		RoutineId, RoutineProgram, Terminator, Type, ValueId, verify::Instruction,
	},
};
use petgraph::{
	algo::toposort,
	graph::{DiGraph, NodeIndex},
	visit::EdgeRef as _,
};
use std::{
	collections::{BTreeMap, BTreeSet},
	num::NonZeroUsize,
};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Effects {
	pub frames: usize,
	pub ordered: bool,
	pub matrix: bool,
	live: bool,
}

#[derive(Debug)]
pub(super) struct CheckedGraph {
	pub effects: Vec<Effects>,
	pub live_blocks: Vec<bool>,
	pub payloads: BTreeSet<usize>,
	pub reset: bool,
	pub last_invocations: BTreeMap<ValueId, NonZeroUsize>,
}

struct Site<'a> {
	// Only instructions in a CFG have a caller order token to check.
	cfg: Option<&'a Instruction<RoutineId>>,
	active: bool,
}
type Calls<'a> = DiGraph<(), Site<'a>, usize>;

pub(super) fn verify(locals: LocalRoutines<'_>) -> Result<CheckedGraph, SemanticError> {
	let program = locals.context.program.candidate;

	let count = program.routines.len();
	// The per-definition allowance in resources::admit covers these facts.
	let mut effects = Vec::with_capacity(count);
	let cfg_calls = program
		.blocks
		.iter()
		.flat_map(|block| &block.instructions)
		.filter(|item| matches!(item.kind, K::Call { .. }))
		.count();
	let edges = sum([cfg_calls, locals.calls.len()])?;
	// CFG admission covers graph nodes, edges and traversal stacks. Each
	// instruction contributes at most two edges, regardless of repetitions.
	let mut graph = Calls::with_capacity(count, edges);
	for routine in &program.routines {
		graph.add_node(());
		effects.push(Effects {
			frames: 0,
			ordered: locals.binding_order.contains(&routine.id),
			live: routine.id == program.entry,
			matrix: matches!(&routine.body, RoutineBody::Coherent(body) if
				body.instructions.iter().any(|item|
					item.modifiers.repeat.get() != 0 &&
					matches!(item.operation, CoherentOperation::Matrix { .. })
				)
			),
		});
	}
	let node = |id: RoutineId| NodeIndex::new(id.index());
	for call in locals.calls {
		let site = Site {
			cfg: None,
			active: call.active,
		};
		graph
			.try_add_edge(node(call.caller), node(call.callee), site)
			.map_err(|_| SemanticError::invalid("missing coherent callee").at(call.span))?;
	}
	for block in &program.blocks {
		let index = block.region.index();
		let local = effects
			.get_mut(index)
			.ok_or_else(|| SemanticError::invalid("missing caller"))?;
		let reachable = locals.reachable.contains(&block.id);
		// An early end in a non-void procedure leaves its caller without
		// the promised value. Even an empty block can require order.
		local.ordered |= matches!(block.terminator, Some(Terminator::End { .. }))
			&& program
				.routines
				.get(index)
				.is_some_and(|row| row.result != Type::Void);
		for item in &block.instructions {
			if let K::Call {
				region,
				ref modifiers,
				..
			} = item.kind
			{
				let site = Site {
					cfg: Some(item),
					active: reachable
						&& match &modifiers.repeat {
							Repetition::Fixed(count) => count.get() != 0,
							Repetition::Loop(factors) => !factors.contains(&PowerFactor::Known(0)),
						},
				};
				graph
					.try_add_edge(node(block.region), node(region), site)
					.map_err(|_| SemanticError::invalid("missing callee").at(item.span))?;
			} else {
				// Local instruction verification proved this order token.
				local.ordered |= item.order.is_some();
			}
		}
	}
	// Iterative topological sort includes disconnected components.
	let order = toposort(&graph, None).map_err(|_| {
		SemanticError::new(ErrorKind::ControlFlow, "recursive calls are unsupported")
	})?;
	let mut checked = CheckedGraph {
		effects,
		live_blocks: Vec::with_capacity(program.blocks.len()),
		payloads: BTreeSet::new(),
		reset: false,
		last_invocations: locals.context.last_invocations,
	};
	checked.check_calls(&graph, &order, locals.remaining.call_depth)?;
	checked.reachability(&graph, &order, program, &locals.reachable)?;
	Ok(checked)
}

impl CheckedGraph {
	pub(super) fn heap(&self) -> Result<usize, SemanticError> {
		// Include a root and a conservative node allowance per five keys.
		let tree = |len: usize| {
			if len == 0 {
				Ok(0)
			} else {
				sum([1, len / 5])?
					.checked_mul(512)
					.ok_or_else(|| SemanticError::budget("routine proof storage"))
			}
		};
		let effects = self
			.effects
			.capacity()
			.checked_mul(size_of::<Effects>())
			.ok_or_else(|| SemanticError::budget("routine effects storage"))?;
		sum([
			effects,
			self.live_blocks.capacity(),
			tree(self.payloads.len())?,
			tree(self.last_invocations.len())?,
		])
	}

	// Each child has its final depth and order before its parent consumes it.
	// No edge loses its obligations at zero repetitions.
	fn check_calls(
		&mut self,
		graph: &Calls<'_>,
		order: &[NodeIndex<usize>],
		limit: usize,
	) -> Result<(), SemanticError> {
		for &caller in order.iter().rev() {
			let mut depth = 0;
			let mut ordered = false;
			let mut matrix = false;
			for edge in graph.edges(caller) {
				let child = self
					.effects
					.get(edge.target().index())
					.ok_or_else(|| SemanticError::invalid("missing callee"))?;
				depth = depth.max(child.frames);
				ordered |= child.ordered;
				// A detached coherent entry may have no path from main.
				// Only live coherent edges contribute matrix requirements.
				matrix |= edge.weight().cfg.is_none() && edge.weight().active && child.matrix;
				if let Some(item) = edge.weight().cfg {
					// Memory on a call means it has classical references. Their
					// dynamic alias and index checks need order in the caller.
					let required = child.ordered || item.kind.memory().is_some();
					if required != item.order.is_some() {
						return Err(SemanticError::invalid(
							"missing or unexpected call order token",
						)
						.at(item.span));
					}
					ordered |= required;
				}
			}
			let frames = sum([depth, 1])?;
			if frames > limit {
				return Err(SemanticError::limit(
					ResourceKind::CallFrames,
					frames,
					limit,
					"call depth budget exceeded",
				));
			}
			let local = self
				.effects
				.get_mut(caller.index())
				.ok_or_else(|| SemanticError::invalid("missing caller"))?;
			local.frames = frames;
			local.ordered |= ordered;
			local.matrix |= matrix;
		}
		Ok(())
	}

	fn live(&self, index: usize) -> bool {
		self.effects.get(index).is_some_and(|e| e.live)
	}

	// Visit each shared body once. A fixed zero retains caller checks but
	// requests no backend operations. Both successors of every branch count.
	fn reachability(
		&mut self,
		graph: &Calls<'_>,
		order: &[NodeIndex<usize>],
		program: &RoutineProgram,
		blocks: &BTreeSet<BlockId>,
	) -> Result<(), SemanticError> {
		for &caller in order {
			if self.live(caller.index()) {
				for edge in graph.edges(caller).filter(|edge| edge.weight().active) {
					self.effects
						.get_mut(edge.target().index())
						.ok_or_else(|| SemanticError::invalid("missing callee"))?
						.live = true;
				}
			}
		}
		for block in &program.blocks {
			let live = self.live(block.region.index()) && blocks.contains(&block.id);
			self.live_blocks.push(live);
			if live {
				for item in &block.instructions {
					match item.kind {
						K::Payload { capture } => {
							self.payloads.insert(capture);
						}
						K::Reset => self.reset = true,
						_ => {}
					}
				}
			}
		}
		for row in &program.routines {
			if self.live(row.id.index())
				&& let RoutineBody::Coherent(body) = &row.body
			{
				for item in &body.instructions {
					if let CoherentOperation::Matrix { capture, .. } = item.operation
						&& item.modifiers.repeat.get() != 0
					{
						self.payloads.insert(capture);
					}
				}
			}
		}
		Ok(())
	}
}
