//! Classical SSA and classical storage retain their own dependencies.
use super::super::{
	Address, ClassicalValue, Frame, QuantumBackend, RuntimeCause, RuntimeValue, VmResult,
	binding_address, get_value, index_runtime_value, initialize_binding, read_address,
	scalar_value, set_value, type_length, write_address, zero_runtime_value,
};
use super::Engine;
use crate::{
	classical::{FloatWidth, ScalarValue},
	ssa::{self, Instruction, InstructionKind, Place, SlotId, Type},
};
impl<B: QuantumBackend> Engine<'_, B> {
	pub(super) fn classical(
		&self,
		frame: &mut Frame,
		instruction: &Instruction,
	) -> VmResult<(), B::Error> {
		if let InstructionKind::Capture { index, ref ty } = instruction.kind {
			let value = self
				.captures
				.get(index)
				.ok_or_else(|| self.fault(RuntimeCause::MissingCapture(index)))?;
			if ty != &Type::Scalar(value.ty()) {
				return Err(self.fault(RuntimeCause::CaptureType(index)));
			}
		}
		evaluate(
			frame,
			instruction,
			&self.program.slots,
			self.inputs,
			self.captures,
		)
		.map_err(|cause| self.fault(cause))
	}

	pub(super) fn resolve_place(
		&self,
		frame: &Frame,
		place: &Place,
	) -> VmResult<Address, B::Error> {
		resolve_place(frame, place, &self.program.slots).map_err(|cause| self.fault(cause))
	}
	pub(super) fn bind_results(
		&self,
		frame: &mut Frame,
		instruction: &Instruction,
		results: Vec<RuntimeValue>,
	) -> VmResult<(), B::Error> {
		bind_results(frame, instruction, results).map_err(|cause| self.fault(cause))
	}
}

#[expect(
	clippy::too_many_lines,
	reason = "The result contracts are adjacent to their classical operations"
)]
pub(in crate::vm) fn evaluate<R, M, E>(
	frame: &mut Frame,
	instruction: &Instruction<R, M>,
	slots: &[ssa::Slot<R>],
	inputs: &crate::vm::RunInputs,
	captures: &[ScalarValue],
) -> Result<(), RuntimeCause<E>> {
	use InstructionKind as K;
	let results = match &instruction.kind {
		K::Constant(value) => vec![RuntimeValue::Classical(ClassicalValue::Scalar(*value))],
		K::Unary { operator, value } => vec![RuntimeValue::Classical(ClassicalValue::Scalar(
			scalar_value(frame, *value)
				.and_then(|value| value.unary(*operator).map_err(RuntimeCause::Value))?,
		))],
		K::Binary {
			operator,
			left,
			right,
		} => vec![RuntimeValue::Classical(ClassicalValue::Scalar(
			scalar_value(frame, *left).and_then(|left| {
				scalar_value(frame, *right)
					.and_then(|right| left.binary(*operator, &right).map_err(RuntimeCause::Value))
			})?,
		))],
		K::Cast { value, ty } => vec![RuntimeValue::Classical(ClassicalValue::Scalar(
			scalar_value(frame, *value)
				.and_then(|value| value.cast(*ty).map_err(RuntimeCause::Value))?,
		))],
		K::GateParameter { value } => {
			let value = scalar_value(frame, *value)
				.and_then(|value| value.to_f64().map_err(RuntimeCause::Value))
				.and_then(|value| {
					ScalarValue::floating(FloatWidth::F64, value).map_err(RuntimeCause::Value)
				})?;
			vec![RuntimeValue::Classical(ClassicalValue::Scalar(value))]
		}
		K::Array { values } => {
			let values = values
				.iter()
				.map(|value| {
					let value = get_value(frame, *value)?;
					let Some(value) = value.into_classical() else {
						return Err(RuntimeCause::InvalidVerifiedProgram(
							"array element is not classical",
						));
					};
					Ok(value)
				})
				.collect::<Result<Vec<_>, _>>()?;
			vec![RuntimeValue::Classical(ClassicalValue::Array(values))]
		}
		K::Builtin { name, arguments } => {
			let arguments = arguments
				.iter()
				.map(|value| scalar_value(frame, *value))
				.collect::<Result<Vec<_>, _>>()?;
			vec![RuntimeValue::Classical(ClassicalValue::Scalar(
				ScalarValue::function(name, &arguments).map_err(RuntimeCause::Value)?,
			))]
		}
		K::Index { value, index } => {
			let value = get_value(frame, *value)?;
			let index = scalar_value(frame, *index)?;
			vec![index_runtime_value(&value, &index)?]
		}
		K::Capture { index, .. } => {
			let value = captures
				.get(*index)
				.ok_or(RuntimeCause::InvalidVerifiedProgram("capture index"))?;
			vec![RuntimeValue::Classical(ClassicalValue::Scalar(*value))]
		}
		K::RangeAdvance { current, step, end } => {
			let current = scalar_value(frame, *current)?;
			let step = scalar_value(frame, *step)?;
			let end = scalar_value(frame, *end)?;
			let (successor, more) = super::super::runtime::advance(current, step, end)?;
			vec![
				RuntimeValue::Classical(ClassicalValue::Scalar(successor)),
				RuntimeValue::Classical(ClassicalValue::Scalar(more)),
			]
		}
		K::Assert {
			condition, message, ..
		} => {
			if !scalar_value(frame, *condition)
				.and_then(|value| value.to_bool().map_err(RuntimeCause::Value))?
			{
				return Err(RuntimeCause::Assertion(message.clone()));
			}
			vec![RuntimeValue::Memory]
		}
		K::Input { slot, .. } => {
			let slot_data = slot_by_id(slots, *slot)?;
			let input = inputs
				.get(&slot_data.name)
				.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("missing admitted input"))?;
			initialize_binding(
				frame,
				*slot,
				RuntimeValue::Classical(crate::vm::runtime::copy_classical(input)),
			)?;
			vec![RuntimeValue::Memory]
		}
		K::AllocateArray { slot, .. } => {
			let ty = &slot_by_id(slots, *slot)?.ty;
			let value = zero_runtime_value(ty)?;
			initialize_binding(frame, *slot, value)?;
			vec![RuntimeValue::Memory]
		}
		K::Load { place, .. } => {
			let address = resolve_place(frame, place, slots)?;
			vec![read_address(&address)?]
		}
		K::Store {
			place,
			value,
			initializing,
			..
		} => {
			let address = resolve_place(frame, place, slots)?;
			let value = get_value(frame, *value)?;
			write_address(&address, value, *initializing)?;
			vec![RuntimeValue::Memory]
		}
		_ => {
			return Err(RuntimeCause::InvalidVerifiedProgram(
				"expected classical instruction",
			));
		}
	};
	bind_results(frame, instruction, results)
}
pub(in crate::vm) fn bind_results<R, M, E>(
	frame: &mut Frame,
	instruction: &Instruction<R, M>,
	results: Vec<RuntimeValue>,
) -> Result<(), RuntimeCause<E>> {
	if results.len() != instruction.results.len() {
		return Err(RuntimeCause::InvalidVerifiedProgram(
			"instruction result count changed after verification",
		));
	}
	for (result, value) in instruction.results.iter().zip(results) {
		set_value(frame, result.id, value)?;
	}
	Ok(())
}

fn slot_by_id<R, E>(slots: &[ssa::Slot<R>], id: SlotId) -> Result<&ssa::Slot<R>, RuntimeCause<E>> {
	slots
		.get(id.index())
		.filter(|slot| slot.id == id)
		.ok_or(RuntimeCause::InvalidVerifiedProgram("missing slot"))
}

pub(in crate::vm) fn resolve_place<R, E>(
	frame: &Frame,
	place: &Place,
	slots: &[ssa::Slot<R>],
) -> Result<Address, RuntimeCause<E>> {
	let binding = frame
		.slots
		.get(place.slot.index())
		.and_then(Option::as_ref)
		.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("missing place binding"))?;
	let mut address = binding_address(binding);
	address
		.path
		.try_reserve_exact(place.indices.len())
		.map_err(|_| RuntimeCause::Allocation)?;
	let mut current = slot_by_id(slots, place.slot)?.ty.clone();
	for index in &place.indices {
		let scalar = scalar_value(frame, *index)?;
		let length = type_length(&current)
			.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("indexed non-collection"))?;
		let index = scalar.to_index(length).map_err(RuntimeCause::Value)?;
		address.path.push(index);
		current = current
			.indexed()
			.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("indexed non-collection"))?;
	}
	Ok(address)
}
