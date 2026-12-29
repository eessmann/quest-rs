//! Validate all source declarations and bodies before pruning and promotion.
//! The draft comes directly from lowering, so its IDs and CFG are trusted.
//! The public executable has its own verifier for arbitrary candidates.
use crate::semantic::draft::Program;
use crate::ssa::{BlockId, Type, ValueId};
use crate::{
	classical::ScalarValue,
	semantic::{CompileLimits, SemanticError},
};
use std::collections::{BTreeMap, BTreeSet};

mod assignment;
mod calls;
mod definitions;
mod gates;
mod graph;
mod instruction;
mod interfaces;
mod resources;

use crate::ssa::dominance::Dominance;
pub(super) use gates::GateDecisions;

pub(super) struct Definition<'a> {
	pub block: BlockId,
	pub order: usize,
	pub ty: &'a Type,
}
pub(super) struct Context<'a> {
	pub program: &'a Program,
	pub values: BTreeMap<ValueId, Definition<'a>>,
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
pub(super) fn verify(
	program: &Program,
	limits: CompileLimits,
	gate_conditions: &BTreeMap<BlockId, crate::SourceSpan>,
	imports: &[super::compile::Import],
) -> Result<GateDecisions, SemanticError> {
	resources::verify(program, limits)?;
	let context = definitions::collect(program)?;
	interfaces::verify(program)?;
	let predecessors = program
		.blocks
		.iter()
		.map(|b| (b.id, b.predecessors.iter().copied().collect()))
		.collect();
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
	assignment::verify(&context, &predecessors)?;
	let calls = calls::verify(program, limits.call_depth)?;
	gates::resolve(&context.for_gates(), gate_conditions, calls, imports)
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

/// Scalar substitution may expose two equal operands or an out-of-range
/// constant that was hidden behind loads at source admission.
pub(super) fn indices(program: &Program) -> Result<(), SemanticError> {
	use crate::semantic::draft::InstructionKind as K;
	if !program
		.blocks
		.iter()
		.flat_map(|block| &block.instructions)
		.any(|item| item.kind.places().any(|place| !place.indices.is_empty()))
	{
		return Ok(());
	}
	let context = definitions::collect(program)?;
	for block in &program.blocks {
		for item in &block.instructions {
			if !item.kind.places().any(|place| !place.indices.is_empty()) {
				continue;
			}
			if matches!(item.kind, K::Gate { .. } | K::Call { .. }) {
				instruction::check(&context, block, item).map_err(|err| err.at(item.span))?;
			}
			for place in item.kind.places() {
				if matches!(
					program.slots.get(place.slot.index()).map(|slot| &slot.ty),
					Some(Type::Qubit(_))
				) {
					assignment::path(&context, place).map_err(|err| err.at(item.span))?;
				}
			}
		}
	}
	Ok(())
}
