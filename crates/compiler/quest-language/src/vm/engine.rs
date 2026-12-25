//! Core interpreter engine: storage setup, budget charging, instruction dispatch, and place resolution.
use super::{
	Address, ClassicalValue, Fault, Frame, InterpreterLimits, PreparedDispatch, QuantumBackend,
	RunInputs, RunOutput, RuntimeCause, RuntimeContext, RuntimeValue, Sink, VmResult,
	binding_address, bit_value, classical_matches, estimate_storage, get_value,
	index_runtime_value, initialize_binding, read_address, scalar_from_i128, scalar_value,
	set_value, type_length, unique_qubits, write_address, zero_runtime_value,
};
use crate::{
	classical::{FloatWidth, ScalarValue, ValueError},
	ssa::{self, Instruction, InstructionKind, Interface, Place, SlotId, Type, VerifiedProgram},
};
use std::collections::BTreeMap;

pub(super) struct Engine<'a, B: QuantumBackend> {
	pub prepared: Option<&'a PreparedDispatch>,
	pub program: &'a ssa::Program,
	pub backend: &'a mut B,
	pub inputs: &'a RunInputs,
	pub captures: &'a [ScalarValue],
	pub limits: InterpreterLimits,
	pub steps: usize,
	pub frames: usize,
	pub completed_quantum: usize,
	pub storage_used: usize,
	pub value_capacity: usize,
	pub qubit_offsets: BTreeMap<SlotId, Vec<usize>>,
	pub context: Vec<RuntimeContext>,
}

impl<'a, B: QuantumBackend> Engine<'a, B> {
	pub(super) fn new(
		verified: &'a VerifiedProgram,
		backend: &'a mut B,
		inputs: &'a RunInputs,
		captures: &'a [ScalarValue],
		limits: InterpreterLimits,
	) -> VmResult<Self, B::Error> {
		if limits.steps == 0 || limits.call_frames == 0 {
			return Err(Fault::bare(RuntimeCause::StepLimit));
		}
		let program = verified.program();
		let value_capacity = program
			.blocks
			.iter()
			.flat_map(|block| {
				block.arguments.iter().chain(
					block
						.instructions
						.iter()
						.flat_map(|instruction| &instruction.results),
				)
			})
			.map(|value| value.id.index())
			.max()
			.map_or(Ok(0), |index| index.checked_add(1).ok_or(()))
			.map_err(|()| Fault::bare(RuntimeCause::StorageLimit))?;
		let storage_used = estimate_storage(program, value_capacity, limits.call_frames)
			.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit))?;
		if storage_used > limits.storage_bytes {
			return Err(Fault::bare(RuntimeCause::StorageLimit));
		}
		let mut qubit_offsets = BTreeMap::new();
		let mut next = 0usize;
		for slot in &program.slots {
			if let Type::Qubit(count) = slot.ty
				&& !slot.reference
			{
				if slot.region != program.entry {
					return Err(Fault::bare(RuntimeCause::InvalidVerifiedProgram(
						"non-global qubit allocation",
					)));
				}
				let end = next
					.checked_add(count)
					.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit))?;
				let mut qubits = Vec::new();
				qubits
					.try_reserve_exact(count)
					.map_err(|_| Fault::bare(RuntimeCause::Allocation))?;
				qubits.extend(next..end);
				qubit_offsets.insert(slot.id, qubits);
				next = end;
			}
		}
		for name in inputs.values.keys() {
			if !program
				.slots
				.iter()
				.any(|slot| slot.interface == Interface::Input && slot.name == *name)
			{
				return Err(Fault::bare(RuntimeCause::UnexpectedInput(name.clone())));
			}
		}
		Ok(Self {
			prepared: None,
			program,
			backend,
			inputs,
			captures,
			limits,
			steps: 0,
			frames: 0,
			completed_quantum: 0,
			storage_used,
			value_capacity,
			qubit_offsets,
			context: Vec::new(),
		})
	}

	pub(super) fn run(mut self) -> VmResult<RunOutput, B::Error> {
		let entry = self.program.entry;
		self.frames = 1;
		self.charge(1)?;
		let entry_block = self
			.program
			.regions
			.get(entry.index())
			.filter(|region| region.id == entry)
			.map(|region| region.entry)
			.ok_or_else(|| {
				self.fault(RuntimeCause::InvalidVerifiedProgram("missing entry region"))
			})?;
		let mut frame = self.make_frame(entry)?;
		self.execute_blocks(
			&mut frame,
			entry_block,
			vec![RuntimeValue::Memory],
			&mut Sink::Backend,
		)?;
		let mut outputs = BTreeMap::new();
		for slot in self
			.program
			.slots
			.iter()
			.filter(|slot| slot.region == entry && slot.interface == Interface::Output)
		{
			let binding = frame
				.slots
				.get(slot.id.index())
				.and_then(Option::as_ref)
				.ok_or_else(|| {
					self.fault(RuntimeCause::InvalidVerifiedProgram("missing output slot"))
				})?;
			let value =
				read_address(&binding_address(binding)).map_err(|cause| self.fault(cause))?;
			let RuntimeValue::Classical(value) = value else {
				return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
					"output is not classical",
				)));
			};
			outputs.insert(slot.name.clone(), value);
		}
		Ok(RunOutput {
			outputs,
			completed_quantum: self.completed_quantum,
			allocated_qubits: self.qubit_offsets.values().map(Vec::len).sum(),
			steps: self.steps,
		})
	}

	pub(super) fn fault(&self, cause: RuntimeCause<B::Error>) -> Box<Fault<B::Error>> {
		Box::new(Fault {
			cause,
			block: self.context.last().map(|context| context.block),
			instruction: None,
			span: None,
			completed_quantum: self.completed_quantum,
			context: self.context.clone(),
		})
	}

	pub(super) fn charge(&mut self, amount: usize) -> VmResult<(), B::Error> {
		self.steps = self
			.steps
			.checked_add(amount)
			.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
		if self.steps > self.limits.steps {
			return Err(self.fault(RuntimeCause::StepLimit));
		}
		Ok(())
	}

	#[expect(
		clippy::too_many_lines,
		reason = "Exhaustive verified SSA dispatch keeps result contracts adjacent to each operation"
	)]
	pub(super) fn execute_instruction(
		&mut self,
		frame: &mut Frame,
		instruction: &Instruction,
		sink: &mut Sink<'_>,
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
						let RuntimeValue::Classical(value) = value else {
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
					self.fault(RuntimeCause::MissingInput(slot_data.name.clone()))
				})?;
				if !classical_matches(input, &slot_data.ty) {
					return Err(self.fault(RuntimeCause::InputType(slot_data.name.clone())));
				}
				initialize_binding(frame, *slot, RuntimeValue::Classical(input.clone()))
					.map_err(|cause| self.fault(cause))?;
				vec![RuntimeValue::Memory]
			}
			K::Allocate { slot, .. } => {
				let qubits = self.qubit_offsets.get(slot).cloned().ok_or_else(|| {
					self.fault(RuntimeCause::InvalidVerifiedProgram(
						"missing qubit allocation",
					))
				})?;
				initialize_binding(frame, *slot, RuntimeValue::Qubits(qubits))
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
			K::Call {
				region,
				arguments,
				controls,
				modifiers,
				..
			} => {
				let result =
					self.execute_call(frame, *region, arguments, controls, modifiers, sink)?;
				result
					.into_iter()
					.chain(std::iter::once(RuntimeValue::Memory))
					.collect()
			}
			K::Gate {
				gate,
				arguments,
				operands,
				modifiers,
				..
			} => {
				if let Some(result) = instruction.results.first()
					&& let Some(requests) = self.prepared.and_then(|p| p.requests_for(result.id))
				{
					self.replay_prepared(requests, sink)?;
				} else {
					self.execute_gate(frame, *gate, arguments, operands, modifiers, sink)?;
				}
				vec![RuntimeValue::Memory]
			}
			K::Measure { place, .. } => {
				let qubits = self.place_qubits(frame, place)?;
				let mut bits = vec![false; qubits.len()];
				for (bit, qubit) in bits.iter_mut().zip(qubits) {
					self.charge(1)?;
					*bit = match sink {
						Sink::Backend => self
							.backend
							.measure(qubit)
							.map_err(|error| self.fault(RuntimeCause::Backend(error)))?,
						Sink::Buffer(_) => {
							return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
								"measurement inside unitary gate",
							)));
						}
					};
					self.completed_quantum = self
						.completed_quantum
						.checked_add(1)
						.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
				}
				vec![
					RuntimeValue::Classical(ClassicalValue::Scalar(
						bit_value(&bits).map_err(|cause| self.fault(cause))?,
					)),
					RuntimeValue::Memory,
				]
			}
			K::Payload {
				capture, places, ..
			} => {
				let mut qubits = Vec::new();
				for place in places {
					qubits.extend(self.place_qubits(frame, place)?);
				}
				unique_qubits(&qubits).map_err(|cause| self.fault(cause))?;
				self.charge(1)?;
				match sink {
					Sink::Backend => {
						let apply = B::PAYLOAD.ok_or_else(|| {
							self.fault(RuntimeCause::InvalidVerifiedProgram("unadmitted payload"))
						})?;
						apply(self.backend, *capture, &qubits)
							.map_err(|error| self.fault(RuntimeCause::Backend(error)))?;
					}
					Sink::Buffer(_) => {
						return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
							"payload inside unitary gate",
						)));
					}
				}
				self.completed_quantum = self
					.completed_quantum
					.checked_add(1)
					.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
				vec![RuntimeValue::Memory]
			}
			K::Reset { place, .. } => {
				for qubit in self.place_qubits(frame, place)? {
					self.charge(1)?;
					match sink {
						Sink::Backend => self
							.backend
							.reset(qubit)
							.map_err(|error| self.fault(RuntimeCause::Backend(error)))?,
						Sink::Buffer(_) => {
							return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
								"reset inside unitary gate",
							)));
						}
					}
					self.completed_quantum = self
						.completed_quantum
						.checked_add(1)
						.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
				}
				vec![RuntimeValue::Memory]
			}
			K::Barrier { places, .. } => {
				let mut qubits = Vec::new();
				for place in places {
					qubits.extend(self.place_qubits(frame, place)?);
				}
				unique_qubits(&qubits).map_err(|cause| self.fault(cause))?;
				self.charge(1)?;
				match sink {
					Sink::Backend => self
						.backend
						.barrier(&qubits)
						.map_err(|error| self.fault(RuntimeCause::Backend(error)))?,
					Sink::Buffer(_) => {
						return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
							"barrier inside unitary gate",
						)));
					}
				}
				self.completed_quantum = self
					.completed_quantum
					.checked_add(1)
					.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
				vec![RuntimeValue::Memory]
			}
		};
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
			.try_reserve(place.indices.len())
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

	pub(super) fn place_qubits(
		&self,
		frame: &Frame,
		place: &Place,
	) -> VmResult<Vec<usize>, B::Error> {
		let value =
			read_address(&self.resolve_place(frame, place)?).map_err(|cause| self.fault(cause))?;
		let RuntimeValue::Qubits(qubits) = value else {
			return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
				"quantum place is not qubits",
			)));
		};
		Ok(qubits)
	}
}
