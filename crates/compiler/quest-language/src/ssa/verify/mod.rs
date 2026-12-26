//! Independent checks on a stored linear candidate.
mod assignment;
mod calls;
mod definitions;
mod graph;
mod instruction;
mod interfaces;
mod ownership;
mod resources;
use super::Program;
use crate::{
	classical::ScalarValue,
	semantic::{CompileLimits, SemanticError},
	ssa::{BackendRequirements, BlockId, Type, ValueId, dominance::Dominance},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Definition<'a> {
	pub block: BlockId,
	pub order: usize,
	pub ty: &'a Type,
}
pub(super) struct Context<'a> {
	pub program: &'a Program,
	pub values: BTreeMap<ValueId, Definition<'a>>,
	pub blocks: Vec<BTreeSet<BlockId>>,
	pub constants: BTreeMap<ValueId, ScalarValue>,
}
impl Context<'_> {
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
	let count = resources::admit(program, limits)?;
	let mut linear = ownership::Ownership::new(program, count);
	let context = definitions::collect(program)?;

	interfaces::verify(&context)?;
	let predecessors = graph::edges(&context)?;
	for (region, blocks) in program.regions.iter().zip(&context.blocks) {
		let positions = if region.id == program.entry {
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
		let dominators = Dominance::new(region.entry, blocks, &predecessors)?;
		for id in blocks {
			let block = program
				.blocks
				.get(id.index())
				.ok_or_else(|| SemanticError::invalid("missing block"))?;
			graph::check_block(&context, block, &dominators)?;
			linear.block(block, &positions)?;
		}
	}
	let reachable = assignment::verify(&context, &predecessors)?;
	calls::verify(program, &reachable, limits.call_depth)
}
