//! CFG edge validation, dominance-checked uses, and block-level memory-state threading.
use super::{Context, Dominance, Type, ValueId, instruction};
use crate::{semantic::SemanticError, semantic::draft::Block};
fn check_use(
	context: &Context<'_>,
	block: &Block,
	order: usize,
	value: ValueId,
	dominators: &Dominance,
) -> Result<(), SemanticError> {
	let definition = context
		.values
		.get(&value)
		.ok_or_else(|| SemanticError::invalid("use of undefined or foreign value"))?;
	if definition.block == block.id {
		if definition.order >= order && definition.order != 0 {
			return Err(SemanticError::invalid("SSA use precedes definition"));
		}
	} else if !dominators.contains(definition.block, block.id) {
		return Err(SemanticError::invalid(
			"SSA definition does not dominate use",
		));
	}
	Ok(())
}
pub(super) fn check_block(
	context: &Context<'_>,
	block: &Block,
	dominators: &Dominance,
) -> Result<(), SemanticError> {
	let mut memory = block
		.arguments
		.first()
		.filter(|value| value.ty == Type::Memory)
		.map(|value| value.id)
		.ok_or_else(|| SemanticError::invalid("block must begin with a memory-state argument"))?;
	for (position, item) in block.instructions.iter().enumerate() {
		let order = position
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("instruction position overflow"))?;
		for operand in item.kind.operands() {
			check_use(context, block, order, operand, dominators)?;
		}
		if item.kind.memory().is_some_and(|input| input != memory) {
			return Err(SemanticError::invalid("effect uses stale memory state"));
		}
		instruction::check(context, block, item).map_err(|error| error.at(item.span))?;
		instruction::gate_effect(context, block, item).map_err(|error| error.at(item.span))?;
		if let Some(result) = item.results.last().filter(|value| value.ty == Type::Memory) {
			memory = result.id;
		}
	}
	let terminator = block
		.terminator
		.as_ref()
		.ok_or_else(|| SemanticError::invalid("unterminated block"))?;
	for value in terminator.operands() {
		check_use(context, block, usize::MAX, value, dominators)?;
	}
	for edge in terminator.edges() {
		if edge.arguments.first() != Some(&memory) {
			return Err(SemanticError::invalid("edge passes stale memory state"));
		}
	}
	instruction::terminator(context, block, terminator, memory)
}
