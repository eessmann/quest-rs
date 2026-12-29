//! Execution of checked routine programs from their control-flow entry.

mod dispatch;
pub mod prepared;
mod procedure;
mod selection;
mod workspace;
use super::{
	AdmittedInputs, Binding, Fault, Frame, InterpreterLimits, QuantumBackend, RunInputs, RunOutput,
	RuntimeCause, RuntimeContext, RuntimeError, RuntimeValue,
	coherent::Coherent,
	execution::{
		Wires, checks, classical,
		registers::{Checked, Registers},
		storage,
	},
	interface::Handlers,
	scalar_value,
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
use workspace::{Capacity, Scratch, Workspace};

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
	cfg: usize,
	capacity: Capacity,
}

// Each suspended caller retains a cursor and the procedure's
// remaining count. Keep the existing allowance for call bindings,
// register tables and their offsets, now shared across frames.
const SUSPENDED: usize = size_of::<[usize; 23]>();
const _: () = assert!(size_of::<(Cursor, Procedure)>() <= SUSPENDED);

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
		let suspended = frames.saturating_sub(1).checked_mul(SUSPENDED)?;
		let cfg =
			storage::cfg_bytes(&table.slots, &table.blocks, frames)?.checked_add(suspended)?;
		let capacity = Capacity::plan(runnable, frames)?;
		let cfg = cfg.max(capacity.peak(runnable)?);
		Some(Self { cfg, capacity })
	}
}

/// All overlapping CFG, caller and coherent walk storage. A run admits
/// these same parts in order, before constructing any frame.
#[cfg(test)]
pub(crate) fn runtime_storage(runnable: Runnable<'_>, call_frames: usize) -> Option<usize> {
	Layout::new(runnable, call_frames)?.required_bytes(
		runnable,
		InterpreterLimits {
			call_frames,
			storage_bytes: usize::MAX,
			..InterpreterLimits::default()
		},
	)
}

impl Layout {
	fn required_bytes(&self, runnable: Runnable<'_>, limits: InterpreterLimits) -> Option<usize> {
		let storage_bytes = limits.storage_bytes.checked_sub(self.cfg)?;
		self.cfg.checked_add(super::coherent::storage_bytes(
			runnable.verified,
			InterpreterLimits {
				storage_bytes,
				..limits
			},
			self.capacity.external,
		)?)
	}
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
	let handlers = Handlers::<B>::admit(program)?;
	let layout = Layout::admit(runnable, limits)?;
	let mut coherent = layout.coherent(runnable, limits)?;
	let mut workspace =
		Workspace::new(runnable, limits, &layout.capacity).map_err(RuntimeError::bare)?;
	workspace.drive(
		runnable,
		prepared.map(PreparedDispatch::publication),
		inputs.inputs,
		&mut coherent,
		Apply::<_, false, _>(Effects {
			handlers,
			backend,
			visit,
		}),
		Engine::output,
	)
}

impl Layout {
	fn admit<E>(
		runnable: Runnable<'_>,
		limits: InterpreterLimits,
	) -> Result<Self, RuntimeError<E>> {
		if limits.steps == 0 {
			return Err(RuntimeError::bare(RuntimeCause::StepLimit));
		}
		if limits.call_frames == 0 {
			return Err(RuntimeError::bare(RuntimeCause::FrameLimit));
		}
		let layout = Self::new(runnable, limits.call_frames)
			.filter(|layout| layout.cfg <= limits.storage_bytes)
			.ok_or_else(|| RuntimeError::bare(RuntimeCause::StorageLimit))?;
		Ok(layout)
	}
	fn coherent<E>(
		&self,
		runnable: Runnable<'_>,
		limits: InterpreterLimits,
	) -> Result<Coherent, RuntimeError<E>> {
		Coherent::new(
			runnable.verified,
			InterpreterLimits {
				storage_bytes: limits.storage_bytes.saturating_sub(self.cfg),
				..limits
			},
			self.capacity.external,
		)
	}
}

struct Effects<'a, B: QuantumBackend, M> {
	handlers: Handlers<'a, B, M>,
	backend: &'a mut B,
	visit: Option<&'a mut Visit<'a, B>>,
}

// The open interpreter and checked replay have a real backend. Admission
// borrows only storage and cannot issue a request.
trait Mode<'a>: 'a {
	type Error;
	type Backend: QuantumBackend<Error = Self::Error>;
	type Matrix: Copy + Fn(&mut Self::Backend, super::MatrixRequest<'_>) -> Result<(), Self::Error>;
	const REPLAY: bool;
	const OBSERVE: bool = false;
	fn observing(&self) -> bool {
		false
	}
	fn observe(&mut self, _event: prepared::AdmissionEvent<'_>) -> bool {
		false
	}
	fn entered(&mut self, _start: usize) {}
	fn wrote(&mut self, _owner: RoutineId, _context: &[RuntimeContext]) {}
	fn returned(&mut self) -> Option<usize> {
		None
	}
	fn activate(
		&mut self,
		_position: super::prepared::Position,
	) -> Result<(), RuntimeError<Self::Error>> {
		Ok(())
	}
	fn effects(&mut self) -> Option<&mut Effects<'a, Self::Backend, Self::Matrix>>;
}

struct Apply<'a, B: QuantumBackend, const REPLAY: bool, M>(Effects<'a, B, M>);
impl<'a, B: QuantumBackend, const REPLAY: bool, M> Mode<'a> for Apply<'a, B, REPLAY, M>
where
	M: Copy + Fn(&mut B, super::MatrixRequest<'_>) -> Result<(), B::Error> + 'a,
{
	type Matrix = M;
	type Error = B::Error;
	type Backend = B;
	const REPLAY: bool = REPLAY;
	fn effects(&mut self) -> Option<&mut Effects<'a, B, M>> {
		Some(&mut self.0)
	}
}

impl Workspace {
	fn drive<'a, 's, M: Mode<'a>, T>(
		&'s mut self,
		runnable: Runnable<'a>,
		prepared: Option<&'a prepared::Publication>,
		inputs: &'s RunInputs,
		coherent: &'s mut Coherent,
		mode: M,
		finish: impl FnOnce(&Engine<'a, 's, M>) -> Result<T, RuntimeError<M::Error>>,
	) -> Result<T, RuntimeError<M::Error>> {
		let mut engine = Engine {
			prepared,
			runnable,
			mode,
			inputs,
			coherent,
			frame: &mut self.frame,
			scratch: &mut self.scratch,
			allocation: &self.allocation,
			allocated_qubits: self.allocated_qubits,
			state: &mut self.state,
		};
		engine.execute(&mut self.registers, &mut self.stack)?;
		finish(&engine)
	}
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

	fn charge<'a, M: Mode<'a>>(&mut self, amount: usize) -> Result<(), RuntimeError<M::Error>> {
		if !M::REPLAY {
			if amount > self.remaining() {
				return Err(self.error(RuntimeCause::StepLimit));
			}
			self.steps = self.steps.saturating_add(amount);
		}
		Ok(())
	}
}

struct Engine<'a, 's, B: Mode<'a>> {
	prepared: Option<&'a prepared::Publication>,
	mode: B,
	runnable: Runnable<'a>,
	inputs: &'s RunInputs,
	frame: &'s mut Frame,
	scratch: &'s mut Scratch,
	coherent: &'s mut Coherent,
	allocation: &'s [Wires],
	allocated_qubits: usize,
	state: &'s mut State,
}

impl<'a, B: Mode<'a>> Engine<'a, '_, B> {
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
	) -> Result<Option<Procedure>, RuntimeError<B::Error>> {
		let table = self.runnable.verified.program();
		let checked = item
			.linear_operands
			.first()
			.and_then(|&id| registers.selection(id));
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
			self.state.charge::<B>(1)?;
		}
		let power = checked.and_then(|group| group.power);
		match &item.kind {
			K::Payload { .. } | K::Barrier { .. } => {
				self.effect((block.id, index), item, registers)?;
			}
			K::Measure | K::Reset => self.sample(item, registers)?,
			K::Gate { .. } => self.gate((block.id, index), item, registers, power)?,
			K::Call { region, .. } => {
				let callee = table
					.routine(*region)
					.ok_or_else(|| self.invalid("callee"))?;
				match callee.body {
					RoutineBody::ControlFlow { entry } => {
						if let Some(call) =
							self.procedure(item, callee, entry, checked, registers)?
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
			K::CheckedTake { .. } => {
				return self
					.scratch
					.check(
						self.frame,
						table,
						(!B::REPLAY).then(|| self.state.remaining()),
						registers,
						item,
						operation,
					)
					.map(|()| None)
					.map_err(|c| self.state.error(c));
			}
			_ => {
				classical::evaluate(
					self.frame,
					item,
					&table.slots,
					self.inputs,
					&self.runnable.verified.captures().scalars,
					|| self.scratch.release(),
				)
				.map_err(|cause| self.state.error(cause))?;
				if let K::Store { place, .. } = &item.kind
					&& let Some(Binding::Reference(address)) =
						self.frame.slots.get(place.slot.index())
					&& let Some(slot) = table.slots.get(address.root)
				{
					self.mode.wrote(slot.region, &self.state.context);
				}
				return Ok(None);
			}
		}
		checks::transport(self.allocation, item, registers).map_err(|c| self.state.error(c))?;
		Ok(None)
	}

	fn block(
		&mut self,
		id: BlockId,
		registers: &mut Registers,
	) -> Result<Cursor, RuntimeError<B::Error>> {
		let block = self
			.runnable
			.verified
			.program()
			.blocks
			.get(id.index())
			.ok_or_else(|| self.invalid("block"))?;
		self.state.location = None;
		self.state.context.push(self.runnable.context(block));
		self.state.charge::<B>(1)?;
		self.frame
			.arguments(&block.arguments)
			.map_err(|c| self.state.error(c))?;
		let previous = registers.push(block);
		for (argument, &wires) in block.linear_arguments.iter().zip(&self.scratch.operands.0) {
			registers
				.set(argument.id, wires)
				.map_err(|c| self.state.error(c))?;
		}
		Ok(Cursor {
			block: id,
			previous,
			next: 0,
		})
	}

	fn execute(
		&mut self,
		registers: &mut Registers,
		stack: &mut Vec<(Cursor, Procedure)>,
	) -> Result<(), RuntimeError<B::Error>> {
		let blocks = &self.runnable.verified.program().blocks;
		let mut current = self.enter(self.runnable.entry, registers)?;
		loop {
			let block = blocks
				.get(current.block.index())
				.ok_or_else(|| self.invalid("block"))?;
			if let Some(item) = block.instructions.get(current.next) {
				let call = self.instruction(block, current.next, item, registers)?;
				current.next = current.next.saturating_add(1);
				if let Some(call) = call {
					self.scratch
						.operands
						.resolve(registers, &item.linear_operands)
						.map_err(|c| self.state.error(c))?;
					let start = self.state.steps;
					let child = self.enter(call.entry, registers)?;
					self.mode.entered(start);
					stack.push((current, call));
					current = child;
				}
				continue;
			}
			self.state.location = None;
			self.state.charge::<B>(1)?;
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
					if scalar_value(self.frame, *condition)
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
					registers.pop(current.previous);
					let Some((parent, mut call)) = stack.pop() else {
						break;
					};
					let index = parent.next.saturating_sub(1);
					let item = blocks
						.get(parent.block.index())
						.and_then(|b| b.instructions.get(index))
						.ok_or_else(|| self.invalid("caller"))?;
					self.state.location = Some((index, item.span));
					let value = match term {
						Terminator::Return {
							value: Some(id), ..
						} => Some(
							super::get_value(self.frame, *id).map_err(|c| self.state.error(c))?,
						),
						_ => None,
					};
					if self.again(&mut call, item, value)? {
						self.scratch
							.operands
							.resolve(registers, &item.linear_operands)
							.map_err(|c| self.state.error(c))?;
						let start = self.state.steps;
						current = self.enter(call.entry, registers)?;
						self.mode.entered(start);
						stack.push((parent, call));
					} else {
						registers.forward(item).map_err(|c| self.state.error(c))?;
						current = parent;
					}
					continue;
				}
			};
			let (_, outputs) = block
				.linear_outputs
				.split_last()
				.ok_or_else(|| self.invalid("order"))?;
			self.scratch
				.operands
				.resolve(registers, outputs)
				.map_err(|c| self.state.error(c))?;
			self.frame.stage(edge).map_err(|c| self.state.error(c))?;
			self.state.context.pop();
			registers.pop(current.previous);
			current = self.block(edge.target, registers)?;
		}
		Ok(())
	}

	fn output(&self) -> Result<RunOutput, RuntimeError<B::Error>> {
		let table = self.runnable.verified.program();
		let mut outputs = BTreeMap::new();
		for slot in &table.slots {
			if slot.interface == Interface::Output {
				let value = self
					.frame
					.output(slot.id, &slot.ty)
					.map_err(|c| self.state.error(c))?;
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
