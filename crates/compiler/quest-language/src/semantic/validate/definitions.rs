//! Collect classical definitions and resolve source constants in value ID order.
use super::{Context, Definition, Program, ValueId};
use crate::{
	classical::{ScalarType, ScalarValue},
	semantic::{
		SemanticError,
		draft::{Instruction, InstructionKind as K},
	},
};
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
	let mut context = Context {
		program,
		values,
		constants: BTreeMap::new(),
	};
	context.resolve_constants(Purpose::Indices);
	Ok(context)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
	Indices,
	Gates,
}

impl Definition<'_> {
	pub(super) fn instruction<'p>(&self, program: &'p Program) -> Option<&'p Instruction> {
		let block = program.blocks.get(self.block.index())?;
		block.instructions.get(self.order.checked_sub(1)?)
	}
}

impl Context<'_> {
	// Extend scalar facts only after checking indices and aliases. A
	// builtin deciding a gate must not make a checked take fail earlier.
	pub(super) fn for_gates(mut self) -> Self {
		if self.program.blocks.iter().any(|block| {
			block
				.instructions
				.iter()
				.any(|item| matches!(item.kind, K::Builtin { .. } | K::Index { .. }))
		}) {
			self.resolve_constants(Purpose::Gates);
		}
		self
	}

	fn resolve_constants(&mut self, purpose: Purpose) {
		// Retain only references into the typed array literals. In particular
		// selecting a row never copies the row or expands a nested array.
		let mut arrays = BTreeMap::<ValueId, &[ValueId]>::new();
		let constants = &mut self.constants;
		for (id, definition) in &self.values {
			if purpose == Purpose::Gates && constants.contains_key(id) {
				continue;
			}
			let item = definition.instruction(self.program);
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
				K::Builtin { name, arguments } if purpose == Purpose::Gates => {
					let values = arguments
						.iter()
						.map(|id| constants.get(id).copied())
						.collect::<Option<Vec<_>>>()?;
					ScalarValue::function(name, &values).ok()
				}
				K::Array { values } if purpose == Purpose::Gates => {
					arrays.insert(*id, values);
					None
				}
				K::Index { value, index } if purpose == Purpose::Gates => {
					let index = constants.get(index)?;
					if let Some(array) = arrays.get(value) {
						let element = array.get(index.to_index(array.len()).ok()?)?;
						if let Some(&row) = arrays.get(element) {
							arrays.insert(*id, row);
						}
						constants.get(element).copied()
					} else {
						let bits = constants.get(value)?;
						let ScalarType::Bit(width) = bits.ty() else {
							return None;
						};
						let position = index.to_index(usize::from(width.value())).ok()?;
						let bit = bits
							.raw_bits()
							.ok()?
							.checked_shr(u32::try_from(position).ok()?)?
							& 1;
						ScalarValue::bitstring(if bit == 0 { "0" } else { "1" }).ok()
					}
				}
				_ => None,
			});
			if let Some(value) = value {
				constants.insert(*id, value);
			}
		}
	}
}
