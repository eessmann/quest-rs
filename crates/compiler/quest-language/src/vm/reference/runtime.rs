//! Runtime cell, frame, and buffer representations.
use super::{
	ClassicalValue, QuantumControl, RuntimeCause, RuntimeContext, RuntimeError,
	ssa::{BlockId, RegionId, SlotId},
};
use crate::{
	GateKind, SourceSpan,
	classical::{ScalarType, ScalarValue, ValueError},
};
use std::{cell::RefCell, rc::Rc};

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

pub(super) struct Fault<E> {
	pub cause: RuntimeCause<E>,
	pub block: Option<BlockId>,
	pub instruction: Option<usize>,
	pub span: Option<SourceSpan>,
	pub completed_measurements: usize,
	pub completed_resets: usize,
	pub context: Vec<RuntimeContext>,
}
impl<E> Fault<E> {
	pub(super) fn bare(cause: RuntimeCause<E>) -> Box<Self> {
		Box::new(Self {
			cause,
			block: None,
			instruction: None,
			span: None,
			completed_measurements: 0,
			completed_resets: 0,
			context: Vec::new(),
		})
	}
	pub(super) fn finish(self) -> RuntimeError<E> {
		RuntimeError {
			cause: self.cause,
			block: self.block,
			instruction: self.instruction,
			span: self.span.map(Box::new),
			completed_measurements: self.completed_measurements,
			completed_resets: self.completed_resets,
			context: self.context.into_boxed_slice(),
		}
	}
}

pub(super) type VmResult<T, E> = Result<T, Box<Fault<E>>>;
