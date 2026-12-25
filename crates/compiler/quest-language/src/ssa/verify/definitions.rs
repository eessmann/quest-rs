//! Region, slot, block, and SSA value-definition ownership verification.
use super::{BlockId, Context, Definition, Program, Type, ValueId};
use crate::{classical::ScalarValue, semantic::SemanticError, ssa};
use std::collections::BTreeMap;

pub(super) fn collect(program: &Program) -> Result<Context<'_>, SemanticError> {
	if program
		.regions
		.get(program.entry.index())
		.is_none_or(|region| region.id != program.entry)
	{
		return Err(SemanticError::invalid("missing program entry"));
	}
	for (index, region) in program.regions.iter().enumerate() {
		if region.id.owner() != program.id || region.id.index() != index {
			return Err(SemanticError::invalid(
				"foreign or duplicate region identity",
			));
		}
		let entry = program
			.blocks
			.get(region.entry.index())
			.ok_or_else(|| SemanticError::invalid("missing region entry"))?;
		if entry.id != region.entry || entry.region != region.id {
			return Err(SemanticError::invalid(
				"region entry belongs to another region",
			));
		}
		for parameter in &region.parameters {
			let slot = program
				.slots
				.get(parameter.index())
				.ok_or_else(|| SemanticError::invalid("missing parameter slot"))?;
			if slot.id != *parameter
				|| slot.region != region.id
				|| slot.interface != ssa::Interface::Parameter
			{
				return Err(SemanticError::invalid(
					"invalid function parameter interface",
				));
			}
		}
	}
	for (index, slot) in program.slots.iter().enumerate() {
		if slot.id.owner() != program.id
			|| slot.id.index() != index
			|| program
				.regions
				.get(slot.region.index())
				.is_none_or(|region| region.id != slot.region)
		{
			return Err(SemanticError::invalid("foreign slot identity"));
		}
	}
	let mut values = BTreeMap::new();
	for (index, block) in program.blocks.iter().enumerate() {
		if block.id.owner() != program.id
			|| block.id.index() != index
			|| !block.sealed
			|| block.terminator.is_none()
		{
			return Err(SemanticError::invalid(
				"foreign, unsealed, or unterminated block",
			));
		}
		if program
			.regions
			.get(block.region.index())
			.is_none_or(|region| region.id != block.region)
		{
			return Err(SemanticError::invalid("foreign block region"));
		}
		for argument in &block.arguments {
			insert_value(program, &mut values, argument, block.id, 0)?;
		}
		for (position, instruction) in block.instructions.iter().enumerate() {
			let order = position
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("instruction position overflow"))?;
			for value in &instruction.results {
				insert_value(program, &mut values, value, block.id, order)?;
			}
		}
	}
	let constants = constant_values(program, &values);
	Ok(Context {
		program,
		values,
		constants,
	})
}
fn constant_values(
	program: &Program,
	definitions: &BTreeMap<ValueId, Definition>,
) -> BTreeMap<ValueId, ScalarValue> {
	use ssa::InstructionKind as K;
	let mut constants: BTreeMap<ValueId, ScalarValue> = BTreeMap::new();
	for (id, definition) in definitions {
		let item = definition.order.checked_sub(1).and_then(|index| {
			program
				.blocks
				.get(definition.block.index())
				.and_then(|block| block.instructions.get(index))
		});
		let value = item.and_then(|item| match &item.kind {
			K::Constant(value) => Some(*value),
			K::Unary { operator, value } => constants.get(value)?.unary(*operator).ok(),
			K::Binary {
				operator,
				left,
				right,
			} => constants
				.get(left)?
				.binary(*operator, constants.get(right)?)
				.ok(),
			K::Cast { value, ty } => constants.get(value)?.cast(*ty).ok(),
			_ => None,
		});
		if let Some(value) = value {
			constants.insert(*id, value);
		}
	}
	constants
}
fn insert_value(
	program: &Program,
	values: &mut BTreeMap<ValueId, Definition>,
	value: &ssa::Value,
	block: BlockId,
	order: usize,
) -> Result<(), SemanticError> {
	if value.id.owner() != program.id
		|| value.ty == Type::Void
		|| values
			.insert(
				value.id,
				Definition {
					block,
					order,
					ty: value.ty.clone(),
				},
			)
			.is_some()
	{
		return Err(SemanticError::invalid(
			"foreign or multiply-defined SSA value",
		));
	}
	Ok(())
}
