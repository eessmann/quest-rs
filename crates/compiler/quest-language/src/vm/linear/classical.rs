//! Classical SSA and classical storage retain their own dependencies.
use super::super::{
	Address, ClassicalValue, Frame, QuantumBackend, RuntimeCause, RuntimeValue, VmResult,
	binding_address, get_value, index_runtime_value, initialize_binding, read_address,
	scalar_from_i128, scalar_value, set_value, type_length, write_address, zero_runtime_value,
};
use super::Engine;
use crate::{
	classical::{FloatWidth, ScalarValue, ValueError},
	ssa::{
		self, Place, SlotId, Type,
		linear::{Instruction, InstructionKind},
	},
};
impl<B: QuantumBackend> Engine<'_, B> {
	#[expect(
		clippy::too_many_lines,
		reason = "The result contracts are adjacent to their classical operations"
	)]
	pub(super) fn classical(
		&self,
		frame: &mut Frame,
		instruction: &Instruction,
	) -> VmResult<(), B::Error> {
		use InstructionKind as K;
		let results = match &instruction.kind {
			K::Constant(value) => vec![RuntimeValue::Classical(ClassicalValue::Scalar(*value))],
			K::Unary { operator, value } => vec![RuntimeValue::Classical(ClassicalValue::Scalar(
				scalar_value(frame, *value)
					.and_then(|value| value.unary(*operator).map_err(RuntimeCause::Value))
					.map_err(|cause| self.fault(cause))?,
			))],
			K::Binary {
				operator,
				left,
				right,
			} => vec![RuntimeValue::Classical(ClassicalValue::Scalar(
				scalar_value(frame, *left)
					.and_then(|left| {
						scalar_value(frame, *right).and_then(|right| {
							left.binary(*operator, &right).map_err(RuntimeCause::Value)
						})
					})
					.map_err(|cause| self.fault(cause))?,
			))],
			K::Cast { value, ty } => vec![RuntimeValue::Classical(ClassicalValue::Scalar(
				scalar_value(frame, *value)
					.and_then(|value| value.cast(*ty).map_err(RuntimeCause::Value))
					.map_err(|cause| self.fault(cause))?,
			))],
			K::GateParameter { value } => {
				let value = scalar_value(frame, *value)
					.and_then(|value| value.to_f64().map_err(RuntimeCause::Value))
					.and_then(|value| {
						ScalarValue::floating(FloatWidth::F64, value).map_err(RuntimeCause::Value)
					})
					.map_err(|cause| self.fault(cause))?;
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
					.collect::<Result<Vec<_>, _>>()
					.map_err(|cause| self.fault(cause))?;
				vec![RuntimeValue::Classical(ClassicalValue::Array(values))]
			}
			K::Builtin { name, arguments } => {
				let arguments = arguments
					.iter()
					.map(|value| scalar_value(frame, *value))
					.collect::<Result<Vec<_>, _>>()
					.map_err(|cause| self.fault(cause))?;
				vec![RuntimeValue::Classical(ClassicalValue::Scalar(
					ScalarValue::function(name, &arguments)
						.map_err(RuntimeCause::Value)
						.map_err(|cause| self.fault(cause))?,
				))]
			}
			K::Index { value, index } => {
				let value = get_value(frame, *value).map_err(|cause| self.fault(cause))?;
				let index = scalar_value(frame, *index).map_err(|cause| self.fault(cause))?;
				vec![index_runtime_value(&value, &index).map_err(|cause| self.fault(cause))?]
			}
			K::Capture { index, ty } => {
				let value = self
					.captures
					.get(*index)
					.ok_or_else(|| self.fault(RuntimeCause::MissingCapture(*index)))?;
				if ty != &Type::Scalar(value.ty()) {
					return Err(self.fault(RuntimeCause::CaptureType(*index)));
				}
				vec![RuntimeValue::Classical(ClassicalValue::Scalar(*value))]
			}
			K::RangeAdvance { current, step, end } => {
				let current = scalar_value(frame, *current).map_err(|cause| self.fault(cause))?;
				let step = scalar_value(frame, *step).map_err(|cause| self.fault(cause))?;
				let end = scalar_value(frame, *end).map_err(|cause| self.fault(cause))?;
				let current_integer = current
					.to_i128()
					.map_err(RuntimeCause::Value)
					.map_err(|cause| self.fault(cause))?;
				let step_integer = step
					.to_i128()
					.map_err(RuntimeCause::Value)
					.map_err(|cause| self.fault(cause))?;
				let end_integer = end
					.to_i128()
					.map_err(RuntimeCause::Value)
					.map_err(|cause| self.fault(cause))?;
				if step_integer == 0 {
					return Err(
						self.fault(RuntimeCause::Assertion("range step cannot be zero".into()))
					);
				}
				let next = current_integer
					.checked_add(step_integer)
					.ok_or_else(|| self.fault(RuntimeCause::Value(ValueError::Overflow)))?;
				let more = if step_integer > 0 {
					next <= end_integer
				} else {
					next >= end_integer
				};
				let successor = if more {
					scalar_from_i128(current.ty(), next).map_err(|cause| self.fault(cause))?
				} else {
					current
				};
				vec![
					RuntimeValue::Classical(ClassicalValue::Scalar(successor)),
					RuntimeValue::Classical(ClassicalValue::Scalar(ScalarValue::boolean(more))),
				]
			}
			K::Assert {
				condition, message, ..
			} => {
				if !scalar_value(frame, *condition)
					.and_then(|value| value.to_bool().map_err(RuntimeCause::Value))
					.map_err(|cause| self.fault(cause))?
				{
					return Err(self.fault(RuntimeCause::Assertion(message.clone())));
				}
				vec![RuntimeValue::Memory]
			}
			K::Input { slot, .. } => {
				let slot_data = self.slot(*slot)?;
				let input = self.inputs.get(&slot_data.name).ok_or_else(|| {
					self.fault(RuntimeCause::InvalidVerifiedProgram(
						"missing admitted input",
					))
				})?;
				initialize_binding(
					frame,
					*slot,
					RuntimeValue::Classical(crate::vm::runtime::copy_classical(input)),
				)
				.map_err(|cause| self.fault(cause))?;
				vec![RuntimeValue::Memory]
			}
			K::AllocateArray { slot, .. } => {
				let ty = &self.slot(*slot)?.ty;
				let value = zero_runtime_value(ty).map_err(|cause| self.fault(cause))?;
				initialize_binding(frame, *slot, value).map_err(|cause| self.fault(cause))?;
				vec![RuntimeValue::Memory]
			}
			K::Load { place, .. } => {
				let address = self.resolve_place(frame, place)?;
				vec![read_address(&address).map_err(|cause| self.fault(cause))?]
			}
			K::Store {
				place,
				value,
				initializing,
				..
			} => {
				let address = self.resolve_place(frame, place)?;
				let value = get_value(frame, *value).map_err(|cause| self.fault(cause))?;
				write_address(&address, value, *initializing).map_err(|cause| self.fault(cause))?;
				vec![RuntimeValue::Memory]
			}
			_ => {
				return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
					"expected classical instruction",
				)));
			}
		};
		self.bind_results(frame, instruction, results)
	}
	pub(super) fn bind_results(
		&self,
		frame: &mut Frame,
		instruction: &Instruction,
		results: Vec<RuntimeValue>,
	) -> VmResult<(), B::Error> {
		if results.len() != instruction.results.len() {
			return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
				"instruction result count changed after verification",
			)));
		}
		for (result, value) in instruction.results.iter().zip(results) {
			set_value(frame, result.id, value).map_err(|cause| self.fault(cause))?;
		}
		Ok(())
	}

	pub(super) fn slot(&self, id: SlotId) -> VmResult<&ssa::Slot, B::Error> {
		self.program
			.slots
			.get(id.index())
			.filter(|slot| slot.id == id)
			.ok_or_else(|| self.fault(RuntimeCause::InvalidVerifiedProgram("missing slot")))
	}

	pub(super) fn resolve_place(
		&self,
		frame: &Frame,
		place: &Place,
	) -> VmResult<Address, B::Error> {
		let binding = frame
			.slots
			.get(place.slot.index())
			.and_then(Option::as_ref)
			.ok_or_else(|| {
				self.fault(RuntimeCause::InvalidVerifiedProgram(
					"missing place binding",
				))
			})?;
		let mut address = binding_address(binding);
		address
			.path
			.try_reserve_exact(place.indices.len())
			.map_err(|_| self.fault(RuntimeCause::Allocation))?;
		let mut current = self.slot(place.slot)?.ty.clone();
		for index in &place.indices {
			let scalar = scalar_value(frame, *index).map_err(|cause| self.fault(cause))?;
			let length = type_length(&current).ok_or_else(|| {
				self.fault(RuntimeCause::InvalidVerifiedProgram(
					"indexed non-collection",
				))
			})?;
			let index = scalar
				.to_index(length)
				.map_err(RuntimeCause::Value)
				.map_err(|cause| self.fault(cause))?;
			address.path.push(index);
			current = current.indexed().ok_or_else(|| {
				self.fault(RuntimeCause::InvalidVerifiedProgram(
					"indexed non-collection",
				))
			})?;
		}
		Ok(address)
	}
}
