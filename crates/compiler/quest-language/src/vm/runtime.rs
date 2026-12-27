//! Internal runtime cell, frame, and buffer representations.
use super::{ClassicalValue, QuantumControl, RuntimeCause};
use crate::{
	GateKind,
	classical::{ScalarType, ScalarValue, ValueError},
};
use std::{cell::RefCell, rc::Rc};

#[derive(Debug, PartialEq)]
pub(super) enum RuntimeValue {
	Memory,
	Classical(ClassicalValue),
}

// A fixed array can have many singleton axes. Skip those iteratively
// during VM-owned copies and teardown. Every remaining recursive step
// doubles the verified element count, so depth is at most usize::BITS.
pub(super) fn copy_classical(mut value: &ClassicalValue) -> ClassicalValue {
	let mut depth = 0usize;
	while let ClassicalValue::Array(items) = value
		&& let [only] = items.as_slice()
	{
		value = only;
		depth = depth.saturating_add(1);
	}
	let mut copy = match value {
		ClassicalValue::Array(items) => {
			ClassicalValue::Array(items.iter().map(copy_classical).collect())
		}
		ClassicalValue::Scalar(scalar) => ClassicalValue::Scalar(*scalar),
	};
	for _ in 0..depth {
		copy = ClassicalValue::Array(vec![copy]);
	}
	copy
}

pub(super) fn clear_classical(value: &mut ClassicalValue) {
	while let ClassicalValue::Array(items) = value {
		if items.len() == 1
			&& let Some(child) = items.pop()
		{
			*value = child;
		} else {
			items.iter_mut().for_each(clear_classical);
			items.clear();
			break;
		}
	}
}

impl Clone for RuntimeValue {
	fn clone(&self) -> Self {
		match self {
			Self::Memory => Self::Memory,
			Self::Classical(value) => Self::Classical(copy_classical(value)),
		}
	}
}
impl Drop for RuntimeValue {
	fn drop(&mut self) {
		if let Self::Classical(value) = self {
			clear_classical(value);
		}
	}
}
impl RuntimeValue {
	pub fn into_classical(mut self) -> Option<ClassicalValue> {
		match &mut self {
			Self::Classical(value) => {
				Some(std::mem::replace(value, ClassicalValue::Array(Vec::new())))
			}
			Self::Memory => None,
		}
	}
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

pub(super) struct Frame {
	pub slots: Vec<Option<Binding>>,
	pub values: Vec<Option<RuntimeValue>>,
	pub sparse_ids: Vec<usize>,
}

impl Frame {
	pub fn value_index(&self, id: crate::ssa::ValueId) -> Option<usize> {
		if self.sparse_ids.is_empty() {
			Some(id.index())
		} else {
			self.sparse_ids.binary_search(&id.index()).ok()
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
