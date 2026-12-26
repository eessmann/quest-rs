//! Public interpreter entry point and internal runtime cell, frame, and buffer representations.
use super::{
	AdmittedInputs, ClassicalValue, Engine, Fault, InterpreterLimits, PreparedDispatch,
	QuantumBackend, QuantumControl, RunInputs, RunOutput, RuntimeCause, RuntimeError,
};
use crate::{
	GateKind,
	classical::{ScalarType, ScalarValue, ValueError},
	ssa::{RegionId, SlotId, VerifiedProgram},
};
use std::{cell::RefCell, rc::Rc};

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

#[derive(Debug, Clone, PartialEq)]
pub(super) enum RuntimeValue {
	Memory,
	Classical(ClassicalValue),
	Qubits(Vec<usize>),
}

pub(super) type Cell = Rc<RefCell<Option<RuntimeValue>>>;

#[derive(Clone)]
pub(super) struct Address {
	pub cell: Cell,
	pub path: Vec<usize>,
}

#[derive(Clone)]
pub(super) enum Binding {
	Owned(Cell),
	Reference(Address),
}

#[derive(Clone)]
pub(super) struct PreparedArgument {
	pub slot: SlotId,
	pub binding: Binding,
	pub mutable: bool,
	pub broadcast_qubit: bool,
}

pub(super) struct Frame {
	pub region: RegionId,
	pub slots: Vec<Option<Binding>>,
	pub values: Vec<Option<RuntimeValue>>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum QuantumKind {
	Builtin(GateKind),
	Oracle(usize),
}
#[derive(Debug, Clone)]
pub(super) struct OwnedGate {
	pub kind: QuantumKind,
	pub parameters: Vec<f64>,
	pub targets: Vec<usize>,
	pub controls: Vec<QuantumControl>,
	pub inverse: bool,
}

pub(super) enum Sink<'a> {
	Backend,
	Buffer(&'a mut GateBuffer),
}

#[derive(Default)]
pub(super) struct GateBuffer {
	pub requests: Vec<OwnedGate>,
	pub bytes: usize,
}

pub(super) struct ModifierValues {
	pub exact_inverse: bool,
	pub inverse: bool,
	pub repetitions: usize,
	pub controls: Vec<bool>,
}

pub(super) fn gate_storage(request: &OwnedGate) -> Option<usize> {
	size_of::<OwnedGate>()
		.checked_add(
			request
				.parameters
				.capacity()
				.checked_mul(size_of::<f64>())?,
		)?
		.checked_add(request.targets.capacity().checked_mul(size_of::<usize>())?)?
		.checked_add(
			request
				.controls
				.capacity()
				.checked_mul(size_of::<QuantumControl>())?,
		)
}

pub(super) fn scalar_from_i128<E>(
	ty: ScalarType,
	value: i128,
) -> Result<ScalarValue, RuntimeCause<E>> {
	match ty {
		ScalarType::Int(width) => ScalarValue::signed(width, value).map_err(RuntimeCause::Value),
		ScalarType::Uint(width) => ScalarValue::unsigned(
			width,
			u64::try_from(value).map_err(|_| RuntimeCause::Value(ValueError::Overflow))?,
		)
		.map_err(RuntimeCause::Value),
		ScalarType::Bit(_) | ScalarType::Angle(_) | ScalarType::Bool | ScalarType::Float(_) => {
			Err(RuntimeCause::InvalidVerifiedProgram("range scalar type"))
		}
	}
}
pub(super) fn bit_value<E>(bits: &[bool]) -> Result<ScalarValue, RuntimeCause<E>> {
	let text = bits
		.iter()
		.rev()
		.map(|bit| if *bit { '1' } else { '0' })
		.collect::<String>();
	ScalarValue::bitstring(&text).map_err(RuntimeCause::Value)
}
