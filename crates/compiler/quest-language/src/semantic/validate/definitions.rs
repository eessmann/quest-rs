//! Collect classical definitions and evaluate constant source indices in ID order.
use super::{Context, Definition, Program, ValueId};
use crate::{classical::ScalarValue, semantic::SemanticError};
use std::collections::BTreeMap;
pub(super) fn collect(program: &Program) -> Result<Context<'_>, SemanticError> {
	let mut values = BTreeMap::new();
	for block in &program.blocks {
		for argument in &block.arguments {
			values.insert(
				argument.id,
				Definition {
					block: block.id,
					order: 0,
					ty: &argument.ty,
				},
			);
		}
		for (position, instruction) in block.instructions.iter().enumerate() {
			let order = position
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("instruction position overflow"))?;
			for value in &instruction.results {
				values.insert(
					value.id,
					Definition {
						block: block.id,
						order,
						ty: &value.ty,
					},
				);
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
	definitions: &BTreeMap<ValueId, Definition<'_>>,
) -> BTreeMap<ValueId, ScalarValue> {
	use crate::semantic::draft::InstructionKind as K;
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
