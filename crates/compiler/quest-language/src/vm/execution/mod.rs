//! Execution of independently verified linear SSA.
mod calls;
pub(super) mod checks;
pub(super) mod classical;
mod dispatch;
mod engine;
mod prepared;
pub(super) mod registers;
pub(super) use registers::Wires;
pub(super) mod storage;

use super::{
	AdmittedInputs, Fault, InterpreterLimits, PreparedDispatch, QuantumBackend, RunInputs,
	RunOutput, RuntimeCause, RuntimeError,
};
use crate::{
	classical::ScalarValue,
	ssa::{InstructionKind as K, VerifiedProgram},
};
use engine::Engine;
pub use storage::{output_storage, runtime_storage};

impl RunInputs {
	/// Admit inputs for the exact linear program snapshot before execution.
	/// # Errors
	/// Reports missing, surplus or ill-typed inputs.
	#[doc(hidden)]
	pub fn admit<E>(
		&self,
		program: &VerifiedProgram,
	) -> Result<AdmittedInputs<'_>, RuntimeError<E>> {
		self.admit_slots(program.slots(), program.snapshot(), |slot| {
			program.blocks().iter().find_map(|block| {
				let (index, item) = block.instructions.iter().enumerate().find(
					|(_, item)| matches!(item.kind, K::Input { slot: id, .. } if id == slot),
				)?;
				Some((block.id, block.region, index, item.span))
			})
		})
	}
}
#[derive(Debug, Clone, Copy)]
pub struct Interpreter {
	limits: InterpreterLimits,
}
impl Default for Interpreter {
	fn default() -> Self {
		Self::new(InterpreterLimits::default())
	}
}
impl Interpreter {
	#[must_use]
	pub const fn new(limits: InterpreterLimits) -> Self {
		Self { limits }
	}

	/// Execute with a checked reusable static-dispatch publication.
	/// # Errors
	/// Rejects a mismatched snapshot or capture set before checking the backend
	/// handlers and running the program with the same failure modes as [`Self::run`].
	pub fn run_prepared<B: QuantumBackend>(
		self,
		program: &VerifiedProgram,
		prepared: &PreparedDispatch,
		backend: &mut B,
		inputs: &RunInputs,
		captures: &[ScalarValue],
	) -> Result<RunOutput, RuntimeError<B::Error>> {
		self.run_admitted(
			program,
			prepared,
			backend,
			&inputs.admit(program)?,
			captures,
		)
	}

	/// Execute with inputs admitted before reserving run storage or seeding a batch.
	/// # Errors
	/// As for [`Self::run_prepared`]. Also rejects inputs admitted for another snapshot.
	#[doc(hidden)]
	pub fn run_admitted<B: QuantumBackend>(
		self,
		program: &VerifiedProgram,
		prepared: &PreparedDispatch,
		backend: &mut B,
		inputs: &AdmittedInputs<'_>,
		captures: &[ScalarValue],
	) -> Result<RunOutput, RuntimeError<B::Error>> {
		if inputs.snapshot != program.snapshot()
			|| prepared.snapshot != program.snapshot()
			|| !prepared.captures_match(captures)
		{
			return Err((*Fault::bare(RuntimeCause::InvalidVerifiedProgram(
				"prepared dispatch publication mismatch",
			)))
			.finish());
		}
		self.execute(program, Some(prepared), backend, inputs.inputs, captures)
	}
	/// Execute one independently verified program.
	///
	/// # Errors
	/// Rejects missing backend handlers and invalid inputs before execution.
	/// Returns a typed, located error for invalid runtime data, exhausted
	/// resources, assertion failure, or a backend failure during execution.
	pub fn run<B: QuantumBackend>(
		self,
		program: &VerifiedProgram,
		backend: &mut B,
		inputs: &RunInputs,
		captures: &[ScalarValue],
	) -> Result<RunOutput, RuntimeError<B::Error>> {
		self.execute(
			program,
			None,
			backend,
			inputs.admit(program)?.inputs,
			captures,
		)
	}

	fn execute<B: QuantumBackend>(
		self,
		program: &VerifiedProgram,
		prepared: Option<&PreparedDispatch>,
		backend: &mut B,
		inputs: &RunInputs,
		captures: &[ScalarValue],
	) -> Result<RunOutput, RuntimeError<B::Error>> {
		let requirements = program.requirements();
		if requirements.payload() && B::PAYLOAD.is_none() {
			return Err(
				(*Fault::bare(RuntimeCause::Unsupported("quantum payload execution"))).finish(),
			);
		}
		if requirements.oracle() && B::ORACLE.is_none() {
			return Err((*Fault::bare(RuntimeCause::Unsupported("oracle execution"))).finish());
		}
		Engine::new(program, backend, inputs, captures, self.limits)
			.and_then(|mut engine| {
				engine.prepared = prepared;
				engine.run()
			})
			.map_err(|fault| (*fault).finish())
	}
}

pub use prepared::prepare_dispatch;

#[cfg(test)]
mod tests;
