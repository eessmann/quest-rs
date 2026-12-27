//! Region, slot, block, and SSA value-definition ownership verification.
use super::{BlockId, Body, Context, Definition, Owner, Root, Tables, Type, ValueId};
use crate::{classical::ScalarValue, semantic::SemanticError, ssa};
use std::collections::{BTreeMap, BTreeSet};

fn root<R: Owner>(program: &Tables<'_, R>) -> Result<Root<R>, SemanticError> {
	let entry = program
		.get(program.entry)
		.ok_or_else(|| SemanticError::invalid("missing program entry"))?;
	Ok(match entry.body {
		Body::Region(region) => Root::Main {
			owner: entry.id,
			block: region.entry,
		},
		Body::ControlFlow(block, _) => Root::Main {
			owner: entry.id,
			block,
		},
		Body::Coherent(..) => Root::Coherent,
	})
}

pub(super) fn collect<R: Owner>(program: Tables<'_, R>) -> Result<Context<'_, R>, SemanticError> {
	let root = root(&program)?;
	for (index, region) in program.signatures().enumerate() {
		if region.id.owner() != program.id || region.id.index() != index {
			return Err(SemanticError::invalid(
				"foreign or duplicate region identity",
			));
		}
		if let Some(id) = region.body.entry() {
			let entry = program
				.blocks
				.get(id.index())
				.ok_or_else(|| SemanticError::invalid("missing region entry"))?;
			if entry.id != id || entry.region != region.id {
				return Err(SemanticError::invalid(
					"region entry belongs to another region",
				));
			}
		}
		for parameter in region.parameters {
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
			|| program.get(slot.region).is_none()
		{
			return Err(SemanticError::invalid("foreign slot identity"));
		}
	}
	let mut context = Context {
		root,
		values: BTreeMap::new(),
		constants: BTreeMap::new(),
		last_invocations: BTreeMap::new(),
		blocks: vec![BTreeSet::new(); program.rows.len()],
		program,
	};
	for (index, block) in context.program.blocks.iter().enumerate() {
		if block.id.owner() != context.program.id
			|| block.id.index() != index
			|| !block.sealed
			|| block.terminator.is_none()
		{
			return Err(SemanticError::invalid(
				"foreign, unsealed, or unterminated block",
			));
		}
		if context.program.get(block.region).is_none() {
			return Err(SemanticError::invalid("foreign block region"));
		}
		context
			.blocks
			.get_mut(block.region.index())
			.ok_or_else(|| SemanticError::invalid("missing region"))?
			.insert(block.id);
		for argument in &block.arguments {
			context.insert_value(argument, block.id, 0)?;
		}
		for (position, instruction) in block.instructions.iter().enumerate() {
			let order = position
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("instruction position overflow"))?;
			if let Some((id, count)) = super::instruction::last_invocation(instruction)? {
				context.last_invocations.insert(id, count);
			}
			for value in &instruction.results {
				context.insert_value(value, block.id, order)?;
			}
		}
	}
	// Constant indices matter only to classical reference aliasing and
	// definite assignment. Quantum origins are checked from linear values.
	if context.program.slots.iter().any(|slot| {
		matches!(
			slot.ty,
			Type::Array { .. } | Type::Scalar(crate::classical::ScalarType::Bit(_))
		)
	}) {
		context.constants = constant_values(&context.program, &context.values);
	}
	Ok(context)
}
fn constant_values<R: Owner>(
	program: &Tables<'_, R>,
	definitions: &BTreeMap<ValueId, Definition<'_>>,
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
impl<'a, R: Owner> Context<'a, R> {
	fn insert_value(
		&mut self,
		value: &'a ssa::Value,
		block: BlockId,
		order: usize,
	) -> Result<(), SemanticError> {
		if value.id.owner() != self.program.id || matches!(value.ty, Type::Void | Type::Qubit(_)) {
			return Err(SemanticError::invalid(
				"foreign or non-classical SSA definition",
			));
		}
		if self
			.values
			.insert(
				value.id,
				Definition {
					block,
					order,
					ty: &value.ty,
				},
			)
			.is_some()
		{
			return Err(SemanticError::invalid("multiply-defined SSA value"));
		}
		Ok(())
	}
}
