//! Execution of checked routine programs from their control-flow entry.

mod dispatch;
pub mod prepared;
mod procedure;
mod selection;
use super::{
	AdmittedInputs, Binding, Fault, Frame, InterpreterLimits, QuantumBackend, RunInputs, RunOutput,
	RuntimeCause, RuntimeContext, RuntimeError, RuntimeValue, binding_address,
	coherent::Coherent,
	edge_values,
	execution::{
		Wires, checks, classical,
		registers::{Registers, Resolved},
		storage,
	},
	interface::Handlers,
	read_address, scalar_value, set_value,
};
use crate::{
	SourceSpan,
	ssa::{
		self, BlockId, InstructionKind as K, Interface, RegionId, RoutineBody, RoutineId,
		Terminator, Type, VerifiedRoutineProgram,
	},
};
use prepared::PreparedDispatch;
use procedure::{Cursor, Procedure};
use std::collections::BTreeMap;

type Modifiers = ssa::CallModifiers<ssa::Repetition>;
type Block = ssa::Block<RoutineId, Modifiers>;
type Instruction = ssa::Instruction<RoutineId, Modifiers>;

/// A verified program whose entry needs no arguments. Run inputs remain explicit.
#[derive(Clone, Copy, Debug)]
pub struct Runnable<'a> {
	verified: &'a VerifiedRoutineProgram,
	entry: BlockId,
}

impl VerifiedRoutineProgram {
	/// Verification already established that a control-flow root is
	/// parameterless and void. A coherent root may only be called.
	#[must_use]
	#[doc(hidden)]
	pub fn runnable(&self) -> Option<Runnable<'_>> {
		let program = self.program();
		let RoutineBody::ControlFlow { entry } = program.routine(program.entry)?.body else {
			return None;
		};
		Some(Runnable {
			verified: self,
			entry,
		})
	}
}

impl Runnable<'_> {
	/// A dispatch publication includes all captures of this exact snapshot.
	#[doc(hidden)]
	#[must_use]
	pub fn owns(self, dispatch: &PreparedDispatch) -> bool {
		!dispatch.projected() && dispatch.snapshot() == self.verified.snapshot()
	}

	/// Admit a batch's inputs for this verified entry before reserving run storage.
	#[doc(hidden)]
	pub fn admit<E>(self, inputs: &RunInputs) -> Result<AdmittedInputs<'_>, RuntimeError<E>> {
		let program = self.verified;
		let table = program.program();
		inputs.admit_slots(&table.slots, program.snapshot(), |slot| {
			table.blocks.iter().find_map(|block| {
				let (index, item) =
					block.instructions.iter().enumerate().find(
						|(_, item)| matches!(item.kind, K::Input {slot: id, ..} if id == slot),
					)?;
				let ctx = self.context(block);
				Some((ctx.block, ctx.region, index, item.span))
			})
		})
	}

	fn context(self, block: &Block) -> RuntimeContext {
		let table = self.verified.program();
		let index = table
			.source
			.get(block.id.index())
			.and_then(Option::as_ref)
			.map_or_else(|| block.id.index(), |source| source.index);
		RuntimeContext {
			region: RegionId::new(table.id, block.region.index()),
			block: BlockId::new(table.id, index),
		}
	}
}

struct Layout {
	frames: usize,
	cfg: usize,
	external: usize,
}

impl Layout {
	fn new(runnable: Runnable<'_>, call_frames: usize) -> Option<Self> {
		let table = runnable.verified.program();
		let frames = call_frames.min(
			table
				.routines
				.iter()
				.filter(|row| matches!(row.body, RoutineBody::ControlFlow { .. }))
				.count(),
		);
		// Every suspended caller stores one cursor and the repeated
		// procedure's binding. The wire vectors are charged in cfg_bytes.
		let suspended = frames
			.saturating_sub(1)
			.checked_mul(size_of::<(Cursor, Procedure)>())?;
		let cfg =
			storage::cfg_bytes(&table.slots, &table.blocks, frames)?.checked_add(suspended)?;
		let external = table
			.blocks
			.iter()
			.flat_map(|block| &block.instructions)
			.filter_map(|item| match &item.kind {
				K::Call { modifiers, .. } => Some(modifiers.controls.len()),
				_ => None,
			})
			.max()
			.unwrap_or(0);
		Some(Self {
			frames,
			cfg,
			external,
		})
	}
}

/// All overlapping CFG, caller and coherent walk storage. A run admits
/// these same parts in order, before constructing any frame.
#[cfg(test)]
pub(super) fn runtime_storage(runnable: Runnable<'_>, call_frames: usize) -> Option<usize> {
	required_bytes(
		runnable,
		InterpreterLimits {
			call_frames,
			storage_bytes: usize::MAX,
			..InterpreterLimits::default()
		},
	)
}

fn required_bytes(runnable: Runnable<'_>, limits: InterpreterLimits) -> Option<usize> {
	let layout = Layout::new(runnable, limits.call_frames)?;
	let storage_bytes = limits.storage_bytes.checked_sub(layout.cfg)?;
	layout.cfg.checked_add(super::coherent::storage_bytes(
		runnable.verified,
		InterpreterLimits {
			storage_bytes,
			..limits
		},
		layout.external,
	)?)
}

/// Run one parameterless entry using the captures of its verified owner.
///
/// # Errors
/// Reports input, handler and resource refusals before effects. Runtime
/// failures include location, context and completed measurements and resets.
pub fn run<B: QuantumBackend>(
	runnable: Runnable<'_>,
	backend: &mut B,
	inputs: &RunInputs,
	limits: InterpreterLimits,
) -> Result<RunOutput, RuntimeError<B::Error>> {
	execute(
		runnable,
		None,
		backend,
		&runnable.admit(inputs)?,
		limits,
		None,
	)
}

/// Replay a publication on its original snapshot with this run's inputs.
pub fn run_prepared<B: QuantumBackend>(
	runnable: Runnable<'_>,
	dispatch: &PreparedDispatch,
	backend: &mut B,
	inputs: &RunInputs,
	limits: InterpreterLimits,
) -> Result<RunOutput, RuntimeError<B::Error>> {
	run_admitted(
		runnable,
		dispatch,
		backend,
		&runnable.admit(inputs)?,
		limits,
	)
}

/// Execute after batch admission. The same snapshot must own both proofs.
pub(crate) fn run_admitted<B: QuantumBackend>(
	runnable: Runnable<'_>,
	dispatch: &PreparedDispatch,
	backend: &mut B,
	inputs: &AdmittedInputs<'_>,
	limits: InterpreterLimits,
) -> Result<RunOutput, RuntimeError<B::Error>> {
	execute(runnable, Some(dispatch), backend, inputs, limits, None)
}

type Visit<'a, B> = dyn FnMut(
		&mut B,
		BlockId,
		usize,
		super::GateRequest<'_>,
	) -> Result<(), RuntimeCause<<B as QuantumBackend>::Error>>
	+ 'a;

/// A projected publication omits displaced gates from both lane tables.
/// Deliver unspecialized CFG requests with their exact source position.
#[doc(hidden)]
pub fn run_projected<B: QuantumBackend>(
	runnable: Runnable<'_>,
	dispatch: &PreparedDispatch,
	backend: &mut B,
	inputs: &AdmittedInputs<'_>,
	limits: InterpreterLimits,
	mut visit: impl FnMut(
		&mut B,
		BlockId,
		usize,
		super::GateRequest<'_>,
	) -> Result<(), RuntimeCause<B::Error>>,
) -> Result<RunOutput, RuntimeError<B::Error>> {
	execute(
		runnable,
		Some(dispatch),
		backend,
		inputs,
		limits,
		Some(&mut visit),
	)
}

fn validate<E>(
	runnable: Runnable<'_>,
	dispatch: Option<&PreparedDispatch>,
	inputs: &AdmittedInputs<'_>,
	projected: bool,
) -> Result<(), RuntimeError<E>> {
	let snapshot = runnable.verified.snapshot();
	if inputs.snapshot != snapshot
		|| dispatch.is_some_and(|dispatch| {
			dispatch.snapshot() != snapshot || dispatch.projected() != projected
		}) {
		return Err(Fault::bare(RuntimeCause::InvalidVerifiedProgram(
			"prepared dispatch publication mismatch",
		))
		.finish());
	}
	Ok(())
}

const fn slot_width(slot: &ssa::Slot<RoutineId>) -> usize {
	match slot.ty {
		Type::Qubit(width) if !slot.reference => width,
		_ => 0,
	}
}

fn allocate(slots: &[ssa::Slot<RoutineId>]) -> (Vec<Wires>, usize) {
	let mut allocated_qubits = 0usize;
	let mut allocation = Vec::with_capacity(slots.len());
	for slot in slots {
		let width = slot_width(slot);
		allocation.push(Wires {
			base: allocated_qubits,
			width,
		});
		allocated_qubits = allocated_qubits.saturating_add(width);
	}
	(allocation, allocated_qubits)
}

fn execute<'a, B: QuantumBackend>(
	runnable: Runnable<'a>,
	prepared: Option<&'a PreparedDispatch>,
	backend: &'a mut B,
	inputs: &AdmittedInputs<'a>,
	limits: InterpreterLimits,
	visit: Option<&'a mut Visit<'a, B>>,
) -> Result<RunOutput, RuntimeError<B::Error>> {
	validate(runnable, prepared, inputs, visit.is_some())?;
	let program = runnable.verified;
	let table = program.program();
	let handlers = Handlers::<B>::admit(program)?;
	if limits.steps == 0 {
		return Err(RuntimeError::bare(RuntimeCause::StepLimit));
	}
	if limits.call_frames == 0 {
		return Err(RuntimeError::bare(RuntimeCause::FrameLimit));
	}
	let Layout {
		frames,
		cfg,
		external,
	} = Layout::new(runnable, limits.call_frames)
		.filter(|layout| layout.cfg <= limits.storage_bytes)
		.ok_or_else(|| RuntimeError::bare(RuntimeCause::StorageLimit))?;
	let coherent = Coherent::new(
		&handlers,
		InterpreterLimits {
			storage_bytes: limits.storage_bytes.saturating_sub(cfg),
			..limits
		},
		external,
	)?;
	let (allocation, allocated_qubits) = allocate(&table.slots);
	Engine {
		prepared,
		visit,
		runnable,
		coherent,
		handlers,
		allocation,
		allocated_qubits,
		inputs: inputs.inputs,
		backend,
		frame: storage::cells(table.slots.len(), &table.blocks),
		state: State {
			limits,
			context: Vec::with_capacity(frames),
			location: None,
			steps: 0,
			completed_measurements: 0,
			completed_resets: 0,
		},
	}
	.execute(frames)
}

struct State {
	limits: InterpreterLimits,
	steps: usize,
	context: Vec<RuntimeContext>,
	location: Option<(usize, Option<SourceSpan>)>,
	completed_measurements: usize,
	completed_resets: usize,
}

impl State {
	const fn remaining(&self) -> usize {
		self.limits.steps.saturating_sub(self.steps)
	}

	fn error<E>(&self, cause: RuntimeCause<E>) -> RuntimeError<E> {
		RuntimeError {
			cause,
			block: self.context.last().map(|ctx| ctx.block),
			instruction: self.location.map(|l| l.0),
			span: self.location.and_then(|l| l.1).map(Box::new),
			context: self.context.as_slice().into(),
			completed_measurements: self.completed_measurements,
			completed_resets: self.completed_resets,
		}
	}

	fn charge<E>(&mut self, amount: usize) -> Result<(), RuntimeError<E>> {
		self.steps = self
			.steps
			.checked_add(amount)
			.filter(|n| *n <= self.limits.steps)
			.ok_or_else(|| self.error(RuntimeCause::StepLimit))?;
		Ok(())
	}
}

struct Engine<'a, B: QuantumBackend> {
	prepared: Option<&'a PreparedDispatch>,
	visit: Option<&'a mut Visit<'a, B>>,
	runnable: Runnable<'a>,
	backend: &'a mut B,
	inputs: &'a RunInputs,
	frame: Frame,
	handlers: Handlers<'a, B>,
	coherent: Coherent<'a, B>,
	allocation: Vec<Wires>,
	allocated_qubits: usize,
	state: State,
}

impl<'a, B: QuantumBackend> Engine<'a, B> {
	fn invalid(&self, message: &'static str) -> RuntimeError<B::Error> {
		self.state
			.error(RuntimeCause::InvalidVerifiedProgram(message))
	}

	fn instruction(
		&mut self,
		block: &Block,
		index: usize,
		item: &'a Instruction,
		registers: &mut Registers,
	) -> Result<Option<Procedure<'a>>, RuntimeError<B::Error>> {
		let table = self.runnable.verified.program();
		let checked = item
			.linear_operands
			.first()
			.and_then(|&id| registers.selection(id))
			.map(std::mem::take);
		let location = if matches!(item.kind, K::CheckedTake { .. }) {
			item.linear_results
				.get(item.linear_operands.len())
				.and_then(|v| registers.consumer(v.id))
				.ok_or_else(|| self.invalid("checked consumer"))?
		} else {
			index
		};
		let operation = block
			.instructions
			.get(location)
			.ok_or_else(|| self.invalid("operation"))?;
		self.state.location = Some((location, operation.span));
		if checked.is_none() && !matches!(item.kind, K::Take { .. } | K::Put | K::PutHeld) {
			self.state.charge(1)?;
		}
		let power = checked.as_ref().and_then(|selection| selection.power);
		match &item.kind {
			K::Payload { .. } | K::Barrier { .. } => self.effect(item, registers)?,
			K::Measure | K::Reset => self.sample(item, registers)?,
			K::Gate { .. } => self.gate((block.id, index), item, registers, power)?,
			K::Call { region, .. } => {
				let callee = table
					.routine(*region)
					.ok_or_else(|| self.invalid("callee"))?;
				match callee.body {
					RoutineBody::ControlFlow { entry } => {
						if let Some(call) =
							self.procedure(item, callee, entry, registers, checked)?
						{
							return Ok(Some(call));
						}
					}
					RoutineBody::Coherent(_) => {
						self.call(item, registers, power, (block.id, location))?;
					}
				}
			}
			K::Allocate { .. } | K::Take { .. } | K::Put | K::PutHeld => {}
			K::CheckedTake { checks } => {
				return selection::check(
					&self.frame,
					table,
					self.state.remaining(),
					registers,
					item,
					operation,
					checks,
				)
				.map(|()| None)
				.map_err(|c| self.state.error(c));
			}
			_ => {
				return classical::evaluate(
					&mut self.frame,
					item,
					&table.slots,
					self.inputs,
					&self.runnable.verified.captures().scalars,
				)
				.map(|()| None)
				.map_err(|cause| self.state.error(cause));
			}
		}
		checks::transport(&self.allocation, item, registers).map_err(|c| self.state.error(c))?;
		Ok(None)
	}

	fn block(
		&mut self,
		id: BlockId,
		incoming: &[Wires],
		arguments: Vec<RuntimeValue>,
	) -> Result<Cursor<'a>, RuntimeError<B::Error>> {
		let block = self
			.runnable
			.verified
			.program()
			.blocks
			.get(id.index())
			.ok_or_else(|| self.invalid("block"))?;
		self.state.location = None;
		self.state.context.push(self.runnable.context(block));
		self.state.charge(1)?;
		for (value, argument) in block.arguments.iter().zip(arguments) {
			set_value(&mut self.frame, value.id, argument).map_err(|c| self.state.error(c))?;
		}
		let mut registers = Registers::new(block);
		for (argument, &wires) in block.linear_arguments.iter().zip(incoming) {
			registers
				.set(argument.id, wires)
				.map_err(|c| self.state.error(c))?;
		}
		Ok(Cursor {
			block,
			registers,
			next: 0,
		})
	}

	fn execute(mut self, frames: usize) -> Result<RunOutput, RuntimeError<B::Error>> {
		let mut stack = Vec::with_capacity(frames.saturating_sub(1));
		let mut current = self.enter(self.runnable.entry, &[])?;
		loop {
			let block = current.block;
			if let Some(item) = block.instructions.get(current.next) {
				let call = self.instruction(block, current.next, item, &mut current.registers)?;
				current.next = current.next.saturating_add(1);
				if let Some(call) = call {
					let child = self.enter(call.entry, &call.wires)?;
					stack.push((current, call));
					current = child;
				}
				continue;
			}
			self.state.location = None;
			self.state.charge(1)?;
			let term = block
				.terminator
				.as_ref()
				.ok_or_else(|| self.invalid("terminator"))?;
			let edge = match term {
				Terminator::Jump(edge) => edge,
				Terminator::Branch {
					condition,
					then_edge,
					else_edge,
				} => {
					if scalar_value(&self.frame, *condition)
						.and_then(|v| v.to_bool().map_err(RuntimeCause::Value))
						.map_err(|cause| self.state.error(cause))?
					{
						then_edge
					} else {
						else_edge
					}
				}
				Terminator::Return { .. } | Terminator::End { .. } => {
					self.state.context.pop();
					let Some((mut parent, mut call)) = stack.pop() else {
						break;
					};
					self.state.location = Some((parent.next.saturating_sub(1), call.item.span));
					let value = match term {
						Terminator::Return {
							value: Some(id), ..
						} => Some(
							super::get_value(&self.frame, *id).map_err(|c| self.state.error(c))?,
						),
						_ => None,
					};
					drop(current);
					if self.again(&mut call, value)? {
						current = self.enter(call.entry, &call.wires)?;
						stack.push((parent, call));
					} else {
						parent
							.registers
							.forward(call.item)
							.map_err(|c| self.state.error(c))?;
						current = parent;
					}
					continue;
				}
			};
			let (_, outputs) = block
				.linear_outputs
				.split_last()
				.ok_or_else(|| self.invalid("order"))?;
			let incoming = current
				.registers
				.resolve(outputs)
				.map_err(|c| self.state.error(c))?;
			let arguments = edge_values(&self.frame, edge).map_err(|c| self.state.error(c))?;
			self.state.context.pop();
			drop(current);
			current = self.block(edge.target, &incoming, arguments)?;
		}
		self.output()
	}

	fn output(&self) -> Result<RunOutput, RuntimeError<B::Error>> {
		let table = self.runnable.verified.program();
		let mut outputs = BTreeMap::new();
		for (slot, binding) in table.slots.iter().zip(&self.frame.slots) {
			if slot.interface == Interface::Output {
				let binding = binding
					.as_ref()
					.ok_or_else(|| self.state.error(RuntimeCause::Uninitialized))?;
				let value = read_address(&binding_address(binding))
					.map_err(|cause| self.state.error(cause))?
					.into_classical()
					.ok_or_else(|| {
						self.state
							.error(RuntimeCause::InvalidVerifiedProgram("output"))
					})?;
				outputs.insert(slot.name.clone(), value);
			}
		}
		Ok(RunOutput {
			outputs,
			allocated_qubits: self.allocated_qubits,
			completed_measurements: self.state.completed_measurements,
			completed_resets: self.state.completed_resets,
			steps: self.state.steps,
		})
	}
}
