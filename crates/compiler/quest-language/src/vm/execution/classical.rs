//! Classical SSA and classical storage retain their own dependencies.
use super::super::{
	Address, Frame, QuantumBackend, RuntimeCause, RuntimeValue, VmResult, get_value, scalar_value,
	set_value,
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
			|| {},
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

pub(in crate::vm) fn evaluate<R, M, E>(
	frame: &mut Frame,
	instruction: &Instruction<R, M>,
	slots: &[ssa::Slot<R>],
	inputs: &crate::vm::RunInputs,
	captures: &[ScalarValue],
	release_scratch: impl FnOnce(),
) -> Result<(), RuntimeCause<E>> {
	use InstructionKind as K;
	use RuntimeValue::{Memory, Scalar};
	let destination = |frame: &Frame| {
		let value = instruction
			.results
			.first()
			.ok_or(RuntimeCause::InvalidVerifiedProgram("missing result"))?;
		frame.span(value.id)
	};
	let result = match &instruction.kind {
		K::Constant(value) => Scalar(*value),
		K::Unary { operator, value } => Scalar(
			scalar_value(frame, *value)?
				.unary(*operator)
				.map_err(RuntimeCause::Value)?,
		),
		K::Binary {
			operator,
			left,
			right,
		} => Scalar(
			scalar_value(frame, *left)?
				.binary(*operator, &scalar_value(frame, *right)?)
				.map_err(RuntimeCause::Value)?,
		),
		K::Cast { value, ty } => Scalar(
			scalar_value(frame, *value)?
				.cast(*ty)
				.map_err(RuntimeCause::Value)?,
		),
		K::GateParameter { value } => {
			let radians = scalar_value(frame, *value)?
				.to_f64()
				.map_err(RuntimeCause::Value)?;
			Scalar(ScalarValue::floating(FloatWidth::F64, radians).map_err(RuntimeCause::Value)?)
		}
		K::Array { values } => frame.literal(destination(frame)?, values)?,
		K::Builtin { name, arguments } => Scalar(builtin(frame, name, arguments)?),
		K::Index { value, index } => frame.index(
			get_value(frame, *value)?,
			scalar_value(frame, *index)?,
			destination(frame)?,
		)?,
		K::Capture { index, .. } => Scalar(
			*captures
				.get(*index)
				.ok_or(RuntimeCause::InvalidVerifiedProgram("capture index"))?,
		),
		K::RangeAdvance { current, step, end } => {
			let (successor, more) = super::super::runtime::advance(
				scalar_value(frame, *current)?,
				scalar_value(frame, *step)?,
				scalar_value(frame, *end)?,
			)?;
			return bind_results(frame, instruction, [Scalar(successor), Scalar(more)]);
		}
		K::Assert {
			condition, message, ..
		} => {
			if !scalar_value(frame, *condition)?
				.to_bool()
				.map_err(RuntimeCause::Value)?
			{
				release_scratch();
				return Err(RuntimeCause::Assertion(message.clone()));
			}
			Memory
		}
		K::Input { slot, .. } => {
			let data = slot_by_id(slots, *slot)?;
			let input = inputs
				.get(&data.name)
				.ok_or(RuntimeCause::InvalidVerifiedProgram(
					"missing admitted input",
				))?;
			frame.initialize(*slot, &data.ty, Some(input))?;
			Memory
		}
		K::AllocateArray { slot, .. } => {
			frame.initialize(*slot, &slot_by_id(slots, *slot)?.ty, None)?;
			Memory
		}
		K::Load { place, .. } => frame.read(resolve_place(frame, place, slots)?)?,
		K::Store {
			place,
			value,
			initializing,
			..
		} => {
			let address = resolve_place(frame, place, slots)?;
			frame.write(address, get_value(frame, *value)?, *initializing)?;
			Memory
		}
		_ => {
			return Err(RuntimeCause::InvalidVerifiedProgram(
				"expected classical instruction",
			));
		}
	};
	bind_results(frame, instruction, [result])
}

pub(in crate::vm) fn bind_results<R, M, E>(
	frame: &mut Frame,
	instruction: &Instruction<R, M>,
	results: impl IntoIterator<Item = RuntimeValue>,
) -> Result<(), RuntimeCause<E>> {
	let mut results = results.into_iter();
	let error = || {
		RuntimeCause::InvalidVerifiedProgram("instruction result count changed after verification")
	};
	for result in &instruction.results {
		set_value(frame, result.id, results.next().ok_or_else(error)?)?;
	}
	if results.next().is_some() {
		return Err(error());
	}
	Ok(())
}

fn builtin<E>(
	frame: &Frame,
	name: &str,
	arguments: &[ssa::ValueId],
) -> Result<ScalarValue, RuntimeCause<E>> {
	let argument = |&id| scalar_value(frame, id);
	let value = match arguments {
		[a] => ScalarValue::function(name, &[argument(a)?]),
		[a, b] => ScalarValue::function(name, &[argument(a)?, argument(b)?]),
		_ => return Err(RuntimeCause::InvalidVerifiedProgram("builtin arity")),
	};
	value.map_err(RuntimeCause::Value)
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
	frame.address(place, &slot_by_id(slots, place.slot)?.ty)
}
