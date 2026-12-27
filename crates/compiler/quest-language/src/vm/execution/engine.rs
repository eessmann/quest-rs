//! Walk the chosen edges in verified instruction order. Administrative linear
//! operations do not add source steps.
use super::super::{
	Binding, ClassicalValue, Fault, Frame, InterpreterLimits, PreparedDispatch, QuantumBackend,
	RunInputs, RunOutput, RuntimeCause, RuntimeContext, RuntimeValue, Sink, VmResult,
	binding_address, bit_value, edge_values, get_value, read_address, scalar_value, set_value,
};
use super::{
	K, VerifiedProgram,
	registers::{Registers, Wires},
	storage::{classical_frame, runtime_storage},
};
use crate::{
	classical::ScalarValue,
	ssa::{Block, Instruction, Interface, Program, RegionId, Terminator, Type},
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

pub(super) struct Engine<'a, B: QuantumBackend> {
	pub prepared: Option<&'a PreparedDispatch>,
	pub program: &'a Program,
	pub verified: &'a VerifiedProgram,
	pub backend: &'a mut B,
	pub inputs: &'a RunInputs,
	pub captures: &'a [ScalarValue],
	pub limits: InterpreterLimits,
	pub steps: usize,
	pub completed_measurements: usize,
	pub completed_resets: usize,
	pub storage_used: usize,
	pub allocation: Vec<Wires>,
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
		if limits.steps == 0 {
			return Err(Fault::bare(RuntimeCause::StepLimit));
		}
		if limits.call_frames == 0 {
			return Err(Fault::bare(RuntimeCause::FrameLimit));
		}
		let storage_used = runtime_storage(verified, limits.call_frames)
			.filter(|&n| n <= limits.storage_bytes)
			.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit))?;
		let program = verified.program();
		// The physical allocation is in slot order even if independent
		// allocations were reordered within the entry block.
		let mut base = 0usize;
		let mut allocation = Vec::with_capacity(program.slots.len());
		for slot in &program.slots {
			let width = if let Type::Qubit(width) = slot.ty
				&& !slot.reference
			{
				width
			} else {
				0
			};
			allocation.push(Wires { base, width });
			base = base
				.checked_add(width)
				.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit))?;
		}
		Ok(Self {
			prepared: None,
			program,
			verified,
			backend,
			inputs,
			captures,
			limits,
			steps: 0,
			completed_measurements: 0,
			completed_resets: 0,
			storage_used,
			allocation,
			context: Vec::with_capacity(limits.call_frames.min(program.regions.len())),
		})
	}

	pub(super) fn run(mut self) -> VmResult<RunOutput, B::Error> {
		let mut frame = classical_frame(self.verified);
		let entry = self.program.entry;
		self.region(&mut frame, entry, Vec::new(), &mut Sink::Backend)?;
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
			let Some(value) = value.into_classical() else {
				return Err(self.fault(RuntimeCause::InvalidVerifiedProgram(
					"output is not classical",
				)));
			};
			outputs.insert(slot.name.clone(), value);
		}
		Ok(RunOutput {
			outputs,
			completed_measurements: self.completed_measurements,
			completed_resets: self.completed_resets,
			allocated_qubits: self.allocation.iter().map(|w| w.width).sum(),
			steps: self.steps,
		})
	}

	pub(super) fn fault(&self, cause: RuntimeCause<B::Error>) -> Box<Fault<B::Error>> {
		Box::new(Fault {
			cause,
			block: self.context.last().map(|context| context.block),
			instruction: None,
			span: None,
			completed_measurements: self.completed_measurements,
			completed_resets: self.completed_resets,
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

	pub(super) fn region(
		&mut self,
		frame: &mut Frame,
		region: RegionId,
		mut incoming: Vec<Wires>,
		sink: &mut Sink<'_>,
	) -> VmResult<Option<RuntimeValue>, B::Error> {
		if self.context.len() >= self.limits.call_frames {
			return Err(self.fault(RuntimeCause::FrameLimit));
		}
		self.charge(1)?;
		// Calls are acyclic. Each active region owns disjoint slots and SSA
		// IDs, and only locals need fresh cells on repeated invocations.
		for (slot, cell) in self.program.slots.iter().zip(&mut frame.slots) {
			if slot.region == region
				&& slot.interface != Interface::Parameter
				&& !matches!(slot.ty, Type::Qubit(_))
			{
				*cell = Some(Binding::Owned(Rc::new(RefCell::new(None))));
			}
		}
		let mut block_id = self
			.program
			.regions
			.get(region.index())
			.ok_or_else(|| self.invalid("region"))?
			.entry;
		let mut arguments = vec![RuntimeValue::Memory];
		loop {
			self.context.push(RuntimeContext {
				region,
				block: block_id,
			});
			self.charge(1)?;
			let block = self
				.program
				.blocks
				.get(block_id.index())
				.ok_or_else(|| self.invalid("block"))?;
			for (value, argument) in block.arguments.iter().zip(arguments) {
				set_value(frame, value.id, argument).map_err(|cause| self.fault(cause))?;
			}
			let mut registers = Registers::new(block);
			for (value, &wires) in block.linear_arguments.iter().zip(&incoming) {
				registers
					.set(value.id, wires)
					.map_err(|cause| self.fault(cause))?;
			}
			let registers = self.instructions(frame, block, registers, sink)?;
			self.charge(1)?;
			let terminator = block
				.terminator
				.as_ref()
				.ok_or_else(|| self.invalid("terminator"))?;
			let edge = match terminator {
				Terminator::Jump(edge) => edge,
				Terminator::Branch {
					condition,
					then_edge,
					else_edge,
				} => {
					if scalar_value(frame, *condition)
						.and_then(|v| v.to_bool().map_err(RuntimeCause::Value))
						.map_err(|c| self.fault(c))?
					{
						then_edge
					} else {
						else_edge
					}
				}
				Terminator::Return { value, .. } => {
					let result = value
						.map(|v| get_value(frame, v))
						.transpose()
						.map_err(|c| self.fault(c))?;
					self.context.pop();
					return Ok(result);
				}
				Terminator::End { .. } => {
					self.context.pop();
					return Ok(None);
				}
			};
			// Save the whole tuple before rebinding a self-edge. The last
			// output is an order dependency and has no physical payload.
			let (_, outputs) = block
				.linear_outputs
				.split_last()
				.ok_or_else(|| self.invalid("order"))?;
			incoming.clear();
			incoming.reserve_exact(outputs.len());
			for &id in outputs {
				incoming.push(registers.get(id).map_err(|c| self.fault(c))?);
			}
			arguments = edge_values(frame, edge).map_err(|c| self.fault(c))?;
			self.context.pop();
			block_id = edge.target;
		}
	}

	fn instructions(
		&mut self,
		frame: &mut Frame,
		block: &Block,
		mut registers: Registers,
		sink: &mut Sink<'_>,
	) -> VmResult<Registers, B::Error> {
		for (index, item) in block.instructions.iter().enumerate() {
			let location = if matches!(item.kind, K::CheckedTake { .. }) {
				item.linear_results
					.get(item.linear_operands.len())
					.and_then(|first| registers.consumer(first.id))
					.ok_or_else(|| self.invalid("checked consumer"))?
			} else {
				index
			};
			if let Err(mut fault) = self.execute(frame, &mut registers, block, location, item, sink)
			{
				if fault.block == Some(block.id) {
					fault.instruction = Some(location);
					fault.span = block.instructions.get(location).and_then(|op| op.span);
				}
				return Err(fault);
			}
		}
		Ok(registers)
	}

	pub(super) fn invalid(&self, what: &'static str) -> Box<Fault<B::Error>> {
		self.fault(RuntimeCause::InvalidVerifiedProgram(what))
	}

	fn execute(
		&mut self,
		frame: &mut Frame,
		registers: &mut Registers,
		block: &Block,
		location: usize,
		item: &Instruction,
		sink: &mut Sink<'_>,
	) -> VmResult<(), B::Error> {
		if !matches!(item.kind, K::Take { .. } | K::Put | K::PutHeld)
			&& item
				.linear_operands
				.first()
				.and_then(|&id| registers.consumer(id))
				.is_none()
		{
			self.charge(1)?;
		}
		match &item.kind {
			K::Allocate { .. } | K::Take { .. } | K::Put | K::PutHeld => {
				self.transport(item, registers)
			}
			K::CheckedTake { checks } => {
				let consumer = block
					.instructions
					.get(location)
					.ok_or_else(|| self.invalid("checked operation"))?;
				self.check(frame, registers, item, consumer, checks)
			}
			K::Measure | K::Reset | K::Payload { .. } | K::Barrier { .. } => {
				self.effect(frame, registers, item, sink)?;
				self.transport(item, registers)
			}
			K::Call { memory, .. } => {
				let result = self.call(frame, registers, item, sink)?;
				let results = result
					.into_iter()
					.chain(memory.map(|_| RuntimeValue::Memory))
					.collect();
				self.bind_results(frame, item, results)?;
				self.transport(item, registers)
			}
			K::Gate { .. } => {
				if let Some(requests) = self
					.prepared
					.and_then(|p| p.requests_for((block.id, location)))
				{
					self.replay_prepared(requests, sink)?;
				} else {
					self.gate(frame, registers, item, sink)?;
				}
				self.transport(item, registers)
			}
			_ => self.classical(frame, item),
		}
	}

	fn effect(
		&mut self,
		frame: &mut Frame,
		registers: &Registers,
		item: &Instruction,
		sink: &Sink<'_>,
	) -> VmResult<(), B::Error> {
		if !matches!(sink, Sink::Backend) {
			if matches!(item.kind, K::Barrier { .. }) {
				// A checked take has already tested bounds and aliases. As in
				// the original interpreter, charge the barrier before failing.
				self.charge(1)?;
				return Err(self.invalid("barrier inside unitary gate"));
			}
			return Err(self.invalid("effect inside unitary gate"));
		}
		let mut operands = item
			.linear_operands
			.iter()
			.map(|&id| registers.get(id).map_err(|cause| self.fault(cause)));
		match item.kind {
			K::Measure | K::Reset => {
				let range = operands
					.next()
					.ok_or_else(|| self.invalid("missing operand"))??;
				if matches!(item.kind, K::Measure) {
					let mut bits = Vec::with_capacity(range.width);
					for qubit in range.range() {
						self.charge(1)?;
						bits.push(
							self.backend
								.measure(qubit)
								.map_err(|e| self.fault(RuntimeCause::Backend(e)))?,
						);
						self.completed_measurements = self.completed_measurements.saturating_add(1);
					}
					let bits = bit_value(&bits).map_err(|c| self.fault(c))?;
					self.bind_results(
						frame,
						item,
						vec![RuntimeValue::Classical(ClassicalValue::Scalar(bits))],
					)
				} else {
					for qubit in range.range() {
						self.charge(1)?;
						self.backend
							.reset(qubit)
							.map_err(|e| self.fault(RuntimeCause::Backend(e)))?;
						self.completed_resets = self.completed_resets.saturating_add(1);
					}
					Ok(())
				}
			}
			K::Payload { .. } | K::Barrier { .. } => {
				let mut targets = Vec::new();
				if !matches!(item.kind, K::Barrier { all: true }) {
					let ranges = registers
						.resolve(&item.linear_operands)
						.map_err(|c| self.fault(c))?;
					targets.reserve_exact(ranges.iter().map(|w| w.width).sum());
					for range in ranges {
						targets.extend(range.range());
					}
				}
				self.charge(1)?;
				let result = if let K::Payload { capture } = item.kind {
					let apply = B::PAYLOAD.ok_or_else(|| self.invalid("unadmitted payload"))?;
					apply(self.backend, capture, &targets)
				} else {
					self.backend.barrier(&targets)
				};
				result.map_err(|e| self.fault(RuntimeCause::Backend(e)))
			}
			_ => Err(self.invalid("expected effect")),
		}
	}
}
