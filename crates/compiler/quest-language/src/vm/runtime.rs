//! Internal runtime cell, frame, and buffer representations.
use super::{QuantumControl, RuntimeCause};
use crate::{
	GateKind,
	classical::{ScalarType, ScalarValue, ValueError},
	ssa::ValueId,
};

/// A row-major slice of the frame's scalar store. Only a transfer
/// between definitions copies elements. Following a reference never does.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Span {
	pub start: usize,
	pub len: usize,
}

impl Span {
	pub const fn range(self) -> std::ops::Range<usize> {
		self.start..self.start.saturating_add(self.len)
	}

	pub const fn child(self, index: usize, len: usize) -> Self {
		Self {
			start: self.start.saturating_add(index.saturating_mul(len)),
			len,
		}
	}
}

#[derive(Debug, Clone, Copy)]
pub(super) enum RuntimeValue {
	Vacant(Span),
	Memory,
	Scalar(ScalarValue),
	Array(Span),
}

impl RuntimeValue {
	pub const fn span(self) -> Span {
		match self {
			Self::Vacant(span) | Self::Array(span) => span,
			Self::Memory | Self::Scalar(_) => Span { start: 0, len: 0 },
		}
	}
}

/// A reference always names the original slot. Singleton dimensions
/// can leave the covered range unchanged even for an indexed place.
#[derive(Debug, Clone, Copy)]
pub(super) struct Address {
	pub root: usize,
	pub span: Span,
	pub indexed: bool,
	pub array: bool,
	pub bit: Option<u8>,
	pub repeated_bit: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Binding {
	Owned(RuntimeValue),
	Reference(Address),
}

impl Binding {
	pub const fn reset(&mut self) {
		if let Self::Owned(value) = self {
			*value = RuntimeValue::Vacant(value.span());
		}
	}
}

pub(super) struct Frame {
	pub slots: Vec<Binding>,
	pub values: Vec<RuntimeValue>,
	pub sparse_ids: Vec<usize>,
	pub data: Vec<ScalarValue>,
	// Simultaneous block arguments use the tail of data until installed.
	pub edge_start: usize,
	pub pending: Vec<RuntimeValue>,
}

impl Frame {
	pub fn value_index<E>(&self, id: ValueId) -> Result<usize, RuntimeCause<E>> {
		if self.sparse_ids.is_empty() {
			Ok(id.index())
		} else {
			self.sparse_ids
				.binary_search(&id.index())
				.map_err(|_| RuntimeCause::InvalidVerifiedProgram("value ID"))
		}
	}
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

pub(super) fn advance<E>(
	current: ScalarValue,
	step: ScalarValue,
	end: ScalarValue,
) -> Result<(ScalarValue, ScalarValue), RuntimeCause<E>> {
	let start = current.to_i128().map_err(RuntimeCause::Value)?;
	let delta = step.to_i128().map_err(RuntimeCause::Value)?;
	let last = end.to_i128().map_err(RuntimeCause::Value)?;
	if delta == 0 {
		return Err(RuntimeCause::Assertion("range step cannot be zero".into()));
	}
	let next = start
		.checked_add(delta)
		.ok_or(RuntimeCause::Value(ValueError::Overflow))?;
	let more = if delta > 0 {
		next <= last
	} else {
		next >= last
	};
	let successor = if more {
		scalar_from_i128(current.ty(), next)?
	} else {
		current
	};
	Ok((successor, ScalarValue::boolean(more)))
}

fn scalar_from_i128<E>(ty: ScalarType, value: i128) -> Result<ScalarValue, RuntimeCause<E>> {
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
