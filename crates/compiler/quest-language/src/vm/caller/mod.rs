//! Bind one coherent call on the chosen effectful path before any dispatch.
mod frame;
mod replay;
mod scalars;
pub(super) use scalars::sizing;
#[cfg(test)]
mod tests;

use super::{
	InterpreterLimits, RuntimeCause, RuntimeContext, RuntimeError,
	repetition::{BoundPower, Broadcast},
};
use crate::{
	SourceSpan,
	ssa::{
		self, BlockId, CoherentBody, CoherentInstruction, CoherentOperation as Op, RegionId,
		RoutineId, VerifiedRoutineProgram,
		bindings::{Action, Site},
	},
};
use frame::{Event, Frame};
pub use replay::{Admitted, Replay};
use scalars::{Evaluation, Scalars, formals};
use std::num::NonZeroUsize;

type Instruction = ssa::Instruction<RoutineId, ssa::CallModifiers<ssa::Repetition>>;

/// Progress at the call, after charging the source instruction.
#[derive(Clone, Copy)]
pub struct Progress<'a> {
	pub context: &'a [RuntimeContext],
	pub steps: usize,
	pub instruction: usize,
	pub span: Option<SourceSpan>,
	pub completed_measurements: usize,
	pub completed_resets: usize,
}

#[derive(Clone, Copy)]
pub struct Invocation<'a> {
	pub routine: RoutineId,
	pub width: NonZeroUsize,
	pub power: BoundPower,
	pub angles: &'a [f64],
}

pub struct Bindings<'a> {
	program: &'a VerifiedRoutineProgram,
	limits: InterpreterLimits,
	stack: Vec<Frame<'a>>,
	scalars: Scalars<'a>,
	seen: Vec<bool>,
	nonempty: Vec<bool>,
	steps: usize,
}

type Result<T, E> = std::result::Result<T, RuntimeCause<E>>;

impl<'a> Bindings<'a> {
	// This is the caller's contribution to peak live storage. The VM
	// separately reserves its enclosing context and quantum walk.
	pub fn storage_bytes(
		program: &VerifiedRoutineProgram,
		limits: InterpreterLimits,
	) -> Option<usize> {
		let table = program.program();
		let depth = limits.call_frames.min(table.routines.len());
		depth
			.checked_mul(const { size_of::<Frame>() + size_of::<RuntimeContext>() })?
			.checked_add(Scalars::bytes(table, limits.storage_bytes)?)?
			.checked_add(table.slots.len())?
			.checked_add(table.routines.len())?
			.checked_add(size_of::<SourceSpan>())
	}
	pub fn new<E>(
		program: &'a VerifiedRoutineProgram,
		limits: InterpreterLimits,
	) -> std::result::Result<Self, RuntimeError<E>> {
		let depth = limits.call_frames.min(program.program().routines.len());
		if Self::storage_bytes(program, limits).is_none_or(|n| n > limits.storage_bytes) {
			return Err(super::Fault::bare(RuntimeCause::StorageLimit).finish());
		}
		let mut stack = Vec::new();
		stack
			.try_reserve_exact(depth)
			.map_err(|_| super::Fault::bare(RuntimeCause::Allocation).finish())?;
		let scalars = Scalars::new(program).map_err(|cause| super::Fault::bare(cause).finish())?;
		let mut seen = Vec::new();
		seen.try_reserve_exact(program.program().slots.len())
			.map_err(|_| super::Fault::bare(RuntimeCause::Allocation).finish())?;
		seen.resize(program.program().slots.len(), false);
		let mut nonempty = Vec::new();
		nonempty
			.try_reserve_exact(program.program().routines.len())
			.map_err(|_| super::Fault::bare(RuntimeCause::Allocation).finish())?;
		nonempty.resize(program.program().routines.len(), false);
		Ok(Self {
			program,
			limits,
			stack,
			scalars,
			seen,
			nonempty,
			steps: 0,
		})
	}

	pub fn admit<E>(
		&mut self,
		call: Invocation<'_>,
		progress: Progress<'_>,
	) -> std::result::Result<Admitted<'_, 'a>, RuntimeError<E>> {
		self.steps = progress.steps;
		self.stack.clear();
		let broadcast = self
			.walk(call, progress.context.len())
			.map_err(|cause| self.error(&progress, cause))?;
		Ok(Admitted {
			bindings: self,
			broadcast,
		})
	}

	fn error<E>(&self, progress: &Progress<'_>, cause: RuntimeCause<E>) -> RuntimeError<E> {
		let mut context =
			Vec::with_capacity(progress.context.len().saturating_add(self.stack.len()));
		context.extend_from_slice(progress.context);
		let mut instruction = progress.context.last().map(|_| progress.instruction);
		let mut span = progress.span;
		for frame in &self.stack {
			let id = frame.id;
			if let Some(index) = frame.block_index() {
				context.push(RuntimeContext {
					region: RegionId::new(id.owner(), id.index()),
					block: BlockId::new(id.owner(), index),
				});
				instruction = frame.current;
				span = frame.span;
			} else if frame.span.is_some() {
				span = frame.span;
			}
		}
		RuntimeError {
			cause,
			block: context.last().map(|ctx| ctx.block),
			instruction,
			span: span.map(Box::new),
			completed_measurements: progress.completed_measurements,
			completed_resets: progress.completed_resets,
			context: context.into_boxed_slice(),
		}
	}

	fn charge<E>(&mut self, amount: usize) -> Result<(), E> {
		self.steps = self
			.steps
			.checked_add(amount)
			.filter(|&steps| steps <= self.limits.steps)
			.ok_or(RuntimeCause::StepLimit)?;
		Ok(())
	}

	fn push<E>(
		&mut self,
		id: RoutineId,
		depth: usize,
		repeat: usize,
		twice: bool,
	) -> Result<(), E> {
		if depth.saturating_add(self.stack.len()) >= self.limits.call_frames {
			return Err(RuntimeCause::FrameLimit);
		}
		self.charge(1)?;
		let frame = Frame::new(self.program.program(), id, repeat, twice)?;
		let source = frame.source.is_some();
		self.stack.push(frame);
		if source {
			self.charge(1)?;
		}
		Ok(())
	}

	// Source gates charge the original dispatch as well as its replay.
	// Synthetic sites have one binding step and only charge actual leaves
	// at replay. The enclosing source call still pays for its child.
	fn dispatch<E>(&mut self, count: usize) -> Result<(), E> {
		if self
			.stack
			.last()
			.is_some_and(|frame| frame.source.is_some())
		{
			self.charge(count)?;
		}
		self.replay_count(count)
	}

	fn replay_count<E>(&mut self, count: usize) -> Result<(), E> {
		let frame = self
			.stack
			.last_mut()
			.ok_or(RuntimeCause::InvalidVerifiedProgram("missing parent"))?;
		// A synthetic count can exceed usize before an enclosing zero
		// eliminates it. One frame step has already been spent, so MAX
		// always exceeds the remaining budget for a positive replay.
		frame.dispatches = frame.dispatches.saturating_add(count);
		Ok(())
	}

	fn bind_child<E>(&mut self, binding: &ssa::RoutineBinding, mode: Evaluation) -> Result<(), E> {
		let table = self.program.program();
		let child = table
			.routine(binding.routine)
			.ok_or(RuntimeCause::InvalidVerifiedProgram("missing child"))?;
		for (id, angle) in formals(table, &child.parameters).zip(&binding.angles) {
			self.scalars.assign(id, self.scalars.angle(angle, mode)?)?;
		}
		Ok(())
	}

	fn phase<E>(&mut self, term: &ssa::PhaseTerm) -> Result<(), E> {
		self.scalars.angle(&term.angle, Evaluation::Check)?;
		self.dispatch(term.repeat.get())
	}

	fn operation<E>(
		&mut self,
		item: &CoherentInstruction,
		ordinal: usize,
		depth: usize,
	) -> Result<(), E> {
		let repeat = item.modifiers.repeat.get();
		match &item.operation {
			Op::Gate { angles, .. } => {
				for angle in angles {
					self.scalars.angle(angle, Evaluation::Check)?;
				}
				self.dispatch(repeat)
			}
			Op::Matrix { .. } => self.dispatch(repeat),
			Op::Fence => Ok(()),
			Op::Call(_) | Op::Select { .. } | Op::Conjugation { .. } => {
				let twice = ordinal == 0 && matches!(&item.operation, Op::Conjugation { .. });
				let binding = item
					.operation
					.bindings()
					.nth(ordinal)
					.ok_or(RuntimeCause::InvalidVerifiedProgram("missing binding"))?;
				self.bind_child(binding, Evaluation::Check)?;
				self.push(binding.routine, depth, repeat, twice)
			}
		}
	}

	fn checkpoint<E>(
		&mut self,
		body: &CoherentBody,
		action: &Action,
		depth: usize,
	) -> Result<(), E> {
		match action {
			Action::Scalar(_) => Ok(()),
			Action::Barrier(operands) => {
				self.scalars.bounds(operands)?;
				self.seen.fill(false);
				for operand in operands {
					let used = self
						.seen
						.get_mut(operand.slot.index())
						.ok_or(RuntimeCause::InvalidVerifiedProgram("barrier slot"))?;
					if std::mem::replace(used, true) {
						return Err(RuntimeCause::Alias);
					}
				}
				self.charge(1)?;
				Err(RuntimeCause::InvalidVerifiedProgram(
					"barrier inside unitary gate",
				))
			}
			Action::Quantum {
				site,
				target,
				operands,
				..
			} => {
				self.scalars.bounds(operands)?;
				match site {
					// Ordinary tuples have disjoint linear origins. A verified
					// collision is precisely a repeated width-one formal.
					Site::Collision(modifiers) => {
						if matches!(target, ssa::bindings::Target::Gate(_)) {
							self.charge(modifiers.repeat.get())?;
						}
						Err(RuntimeCause::Alias)
					}
					Site::Edited(edit) => {
						for &id in &edit.radians {
							self.scalars
								.angle(&ssa::RoutineAngle::Value(id), Evaluation::Check)?;
						}
						// The original dispatch is caller work. Each emitted gate
						// projects already checked arguments and replays once.
						self.charge(edit.original.repeat.get())?;
						self.replay_count(edit.emissions.len())
					}
					Site::Phase(index) => self.phase(
						body.phase
							.get(*index)
							.ok_or(RuntimeCause::InvalidVerifiedProgram("missing phase"))?,
					),
					Site::Operation(index) => self.operation(
						body.instructions.get(*index).ok_or(
							RuntimeCause::InvalidVerifiedProgram("missing quantum instruction"),
						)?,
						0,
						depth,
					),
				}
			}
		}
	}

	fn lane<E>(&mut self, routine: RoutineId, depth: usize) -> Result<usize, E> {
		self.push(routine, depth, 1, false)?;
		while let Some(frame) = self.stack.last_mut() {
			let body = frame.body;
			match frame.next()? {
				Event::Source(items, action) => {
					self.charge(1)?;
					for item in items {
						self.scalars.evaluate(item)?;
					}
					self.checkpoint(body, action, depth)?;
				}
				Event::NextBlock => {
					self.charge(1)?;
					self.stack
						.last_mut()
						.ok_or(RuntimeCause::InvalidVerifiedProgram("missing block"))?
						.advance();
					self.charge(1)?;
				}
				Event::Scalar(item) => {
					self.charge(1)?;
					self.scalars.evaluate(item)?;
				}
				Event::Phase(term) => {
					self.charge(1)?;
					self.phase(term)?;
				}
				Event::Operation(item, ordinal) => {
					if ordinal == 0 {
						self.charge(1)?;
					}
					self.operation(item, ordinal, depth)?;
				}
				Event::Return => {
					if frame.source.is_some() {
						self.charge(1)?;
					}
					let done = self
						.stack
						.pop()
						.ok_or(RuntimeCause::InvalidVerifiedProgram("missing frame"))?;
					// Counts depend only on fixed modifiers and the verified
					// structure. Keep one bit per definition, never per path.
					*self
						.nonempty
						.get_mut(done.id.index())
						.ok_or(RuntimeCause::InvalidVerifiedProgram("invalid frame"))? =
						done.dispatches != 0;
					if self.stack.is_empty() {
						return Ok(done.dispatches);
					}
					let count = done.dispatches.saturating_mul(done.repeat);
					let count = if done.twice {
						count.saturating_mul(2)
					} else {
						count
					};
					self.dispatch(count)?;
				}
			}
		}
		Err(RuntimeCause::InvalidVerifiedProgram("missing root"))
	}

	fn walk<E>(&mut self, call: Invocation<'_>, depth: usize) -> Result<Broadcast, E> {
		let table = self.program.program();
		let root = table
			.routine(call.routine)
			.ok_or(RuntimeCause::InvalidVerifiedProgram("missing root"))?;
		if formals(table, &root.parameters).count() != call.angles.len() {
			return Err(RuntimeCause::InvalidVerifiedProgram("caller angle count"));
		}
		for (id, &value) in formals(table, &root.parameters).zip(call.angles) {
			self.scalars.assign(id, value)?;
		}
		let mut total = 0usize;
		for _ in 0..call.width.get() {
			total = total.saturating_add(self.lane(call.routine, depth)?);
		}
		let broadcast = call.power.call(
			call.width,
			total,
			self.limits.steps.saturating_sub(self.steps),
		)?;
		self.charge(broadcast.steps())?;
		self.stack.push(Frame::new(table, call.routine, 1, false)?);
		Ok(broadcast)
	}
}
