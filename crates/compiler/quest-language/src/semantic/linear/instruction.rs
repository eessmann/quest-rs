//! Preserve classical values, separating quantum inputs from their source operation.
use super::{Builder, Draft, K, Place, Type, ssa};
use crate::semantic::draft;

impl<R: super::Destination> Builder<'_, R> {
	pub(super) fn lower(
		&mut self,
		source: Draft,
	) -> Result<(super::Kind<R>, Vec<Place>), super::SemanticError> {
		let memory = self.memory;
		let kind = match source {
			Draft::Constant(value) => K::Constant(value),
			Draft::Unary { operator, value } => K::Unary { operator, value },
			Draft::Binary {
				left,
				right,
				operator,
			} => K::Binary {
				left,
				right,
				operator,
			},
			Draft::Cast { value, ty } => K::Cast { value, ty },
			Draft::Index { value, index } => K::Index { value, index },
			Draft::Array { values } => K::Array { values },
			Draft::Capture { index, ty } => K::Capture { index, ty },
			Draft::GateParameter { value } => K::GateParameter { value },
			Draft::Builtin { name, arguments } => K::Builtin { name, arguments },
			Draft::RangeAdvance { current, step, end } => K::RangeAdvance { current, step, end },
			Draft::Assert {
				condition, message, ..
			} => K::Assert {
				condition,
				message,
				memory,
			},
			Draft::Input { slot, .. } => K::Input { slot, memory },
			Draft::Load { place, .. } => K::Load { place, memory },
			Draft::Store {
				place,
				value,
				initializing,
				..
			} => K::Store {
				place,
				value,
				initializing,
				memory,
			},
			Draft::AllocateArray { slot, .. } => K::AllocateArray { slot, memory },
			Draft::Allocate { slot, .. } => K::Allocate { slot },
			Draft::Gate {
				gate,
				arguments,
				operands,
				modifiers,
				..
			} => {
				let modifiers =
					R::modifiers(self.facts, modifiers, ssa::RepeatCount::ONE, self.values)?;
				return Ok((
					K::Gate {
						gate,
						arguments,
						modifiers,
					},
					operands,
				));
			}
			Draft::Barrier { places, .. } => {
				return Ok((
					K::Barrier {
						all: places.is_empty(),
					},
					places,
				));
			}
			Draft::Measure { place, .. } => return Ok((K::Measure, vec![place])),
			Draft::Reset { place, .. } => return Ok((K::Reset, vec![place])),
			Draft::Payload {
				capture, places, ..
			} => return Ok((K::Payload { capture }, places)),
			Draft::Call {
				region,
				arguments,
				controls,
				modifiers,
				repeat,
				..
			} => {
				let (arguments, mut places) = self.arguments(arguments);
				let memory = arguments
					.iter()
					.any(|arg| matches!(arg, ssa::CallArgument::Reference { .. }))
					.then_some(memory);
				places.extend(controls);
				return Ok((
					K::Call {
						region: R::id(region),
						arguments,
						modifiers: R::modifiers(self.facts, modifiers, repeat, self.values)?,
						memory,
					},
					places,
				));
			}
		};
		Ok((kind, Vec::new()))
	}

	fn arguments(&self, source: Vec<draft::CallArgument>) -> (Vec<ssa::CallArgument>, Vec<Place>) {
		let mut places = Vec::new();
		let signature = source
			.into_iter()
			.map(|arg| match arg {
				draft::CallArgument::Value(id) => ssa::CallArgument::Value(id),
				draft::CallArgument::Reference { place, .. }
					if self
						.slots
						.get(place.slot.index())
						.is_some_and(|s| matches!(s.ty, Type::Qubit(_))) =>
				{
					places.push(place);
					ssa::CallArgument::Quantum
				}
				draft::CallArgument::Reference { place, mutable } => {
					ssa::CallArgument::Reference { place, mutable }
				}
			})
			.collect();
		(signature, places)
	}
}
