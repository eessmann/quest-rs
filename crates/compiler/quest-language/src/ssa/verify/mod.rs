//! Independent SSA verifier organized by checked invariant.
use super::{BackendRequirements, BlockId, Program, Type, ValueId};
use crate::{
	classical::ScalarValue,
	semantic::{CompileLimits, SemanticError},
};
use std::collections::{BTreeMap, BTreeSet};

mod assignment;
mod calls;
mod definitions;
mod dominance;
mod graph;
mod instruction;
mod interfaces;
mod resources;

pub(in crate::ssa) use dominance::Dominance;

pub(super) struct Definition {
	pub block: BlockId,
	pub order: usize,
	pub ty: Type,
}
pub(super) struct Context<'a> {
	pub program: &'a Program,
	pub values: BTreeMap<ValueId, Definition>,
	pub constants: BTreeMap<ValueId, ScalarValue>,
}
impl Context<'_> {
	pub fn ty(&self, value: ValueId) -> Result<&Type, SemanticError> {
		self.values
			.get(&value)
			.map(|definition| &definition.ty)
			.ok_or_else(|| SemanticError::invalid("unknown or foreign SSA value"))
	}
}
pub(super) fn verify(
	program: &Program,
	limits: CompileLimits,
) -> Result<BackendRequirements, SemanticError> {
	resources::verify(program, limits)?;
	let context = definitions::collect(program)?;
	interfaces::verify(program)?;
	let predecessors = graph::edges(&context)?;
	for region in &program.regions {
		let blocks = program
			.blocks
			.iter()
			.filter(|block| block.region == region.id)
			.map(|block| block.id)
			.collect::<BTreeSet<_>>();
		let dominators = Dominance::new(region.entry, &blocks, &predecessors)?;
		for id in &blocks {
			let block = program
				.blocks
				.get(id.index())
				.ok_or_else(|| SemanticError::invalid("missing block"))?;
			graph::check_block(&context, block, &dominators)?;
		}
	}
	let reachable = assignment::verify(&context, &predecessors)?;
	calls::verify(program, &reachable, limits.call_depth)
}
pub(super) fn node_count(program: &Program) -> Result<usize, SemanticError> {
	let mut nodes = program.regions.len();
	for block in &program.blocks {
		nodes = nodes
			.checked_add(block.arguments.len())
			.and_then(|count| count.checked_add(block.instructions.len()))
			.ok_or_else(|| SemanticError::budget("IR node count overflow"))?;
		for instruction in &block.instructions {
			nodes = nodes
				.checked_add(instruction.results.len())
				.ok_or_else(|| SemanticError::budget("IR value count overflow"))?;
		}
	}
	Ok(nodes)
}
