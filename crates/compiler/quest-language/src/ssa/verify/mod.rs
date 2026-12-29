//! Independent checks on a stored linear candidate.
mod assignment;
mod calls;
mod coherent;
mod definitions;
mod graph;
mod instruction;
mod interfaces;
mod ownership;
mod resources;
pub(super) mod routines;
mod tables;
use super::Program;
use crate::{
	classical::ScalarValue,
	semantic::{CompileLimits, SemanticError},
	ssa::{BackendRequirements, BlockId, Type, ValueId, dominance::Dominance},
};
use std::collections::{BTreeMap, BTreeSet};
use tables::{Block, Body, Instruction, Owner, Signature, Tables};

struct Definition<'a> {
	pub block: BlockId,
	pub order: usize,
	pub ty: &'a Type,
}

// Only runnable mains own allocations and program I/O. A coherent root
// has the same formal interface as a coherent child.
#[derive(Clone, Copy)]
enum Root<R> {
	Main { owner: R, block: BlockId },
	Coherent,
}

impl<R: Copy> Root<R> {
	const fn main(self) -> Option<R> {
		match self {
			Self::Main { owner, .. } => Some(owner),
			Self::Coherent => None,
		}
	}
}

struct Context<'a, R: Owner> {
	root: Root<R>,
	pub program: Tables<'a, R>,
	pub values: BTreeMap<ValueId, Definition<'a>>,
	pub blocks: Vec<BTreeSet<BlockId>>,
	pub constants: BTreeMap<ValueId, ScalarValue>,
	// A repeated procedure defines its classical result on the final
	// invocation. Memory transport alone needs no invocation.
	last_invocations: BTreeMap<ValueId, std::num::NonZeroUsize>,
}
impl<R: Owner> Context<'_, R> {
	pub fn ty(&self, value: ValueId) -> Result<&Type, SemanticError> {
		self.values
			.get(&value)
			.map(|definition| definition.ty)
			.ok_or_else(|| SemanticError::invalid("unknown or foreign SSA value"))
	}
}

pub(super) struct Summary {
	pub requirements: BackendRequirements,
	pub reachable_payloads: BTreeSet<usize>,
	pub reachable_oracles: BTreeSet<usize>,
	pub reachable_reset: bool,
}

pub(super) fn verify(program: &Program, limits: CompileLimits) -> Result<Summary, SemanticError> {
	let admitted = resources::admit(&crate::ssa::RegionId::tables(program), limits)?;
	let cfg = control_flow::<crate::ssa::RegionId>(program, &admitted)?;
	calls::verify(cfg)
}

// Keep facts tied to the candidate. Only subsequent verification stages
// consume this value. It confers no right to execute a routine.
struct ControlFlow<'a, R: Owner> {
	context: Context<'a, R>,
	linear: ownership::Ownership<'a, R>,
	reachable: BTreeSet<BlockId>,
	remaining: CompileLimits,
}

#[cfg(test)]
mod tests;

fn control_flow<'a, R: Owner>(
	candidate: &'a R::Candidate,
	admitted: &resources::Admission,
) -> Result<ControlFlow<'a, R>, SemanticError> {
	let program = R::tables(candidate);
	let mut linear = ownership::Ownership::<R>::new(R::tables(candidate), admitted.linear);
	let context = definitions::collect(program)?;
	let program = &context.program;

	interfaces::verify(&context)?;
	let predecessors = graph::edges(&context)?;
	for (region, blocks) in program.signatures().zip(&context.blocks) {
		let Some(entry) = region.body.entry() else {
			continue;
		};
		let positions = if matches!(region.body, Body::Coherent(..)) {
			Vec::new()
		} else if Some(region.id) == context.root.main() {
			program
				.slots
				.iter()
				.filter(|slot| slot.region == region.id && matches!(slot.ty, Type::Qubit(_)))
				.map(|slot| slot.id)
				.collect::<Vec<_>>()
		} else {
			region
				.parameters
				.iter()
				.copied()
				.filter(|id| {
					program
						.slots
						.get(id.index())
						.is_some_and(|slot| matches!(slot.ty, Type::Qubit(_)))
				})
				.collect()
		};
		let dominators = Dominance::new(entry, blocks, &predecessors)?;
		for id in blocks {
			let block = program
				.blocks
				.get(id.index())
				.ok_or_else(|| SemanticError::invalid("missing block"))?;
			graph::check_block(&context, &region, block, &dominators)?;
			linear.block(block, &positions, context.root)?;
		}
	}
	let reachable = assignment::verify(&context, &predecessors)?;
	Ok(ControlFlow {
		context,
		linear,
		reachable,
		remaining: admitted.remaining,
	})
}
