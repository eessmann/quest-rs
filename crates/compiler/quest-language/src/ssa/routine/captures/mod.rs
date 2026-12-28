//! Bind external values to one untrusted candidate, without issuing a snapshot.
use super::{CoherentOperation, CompileLimits, RoutineBody, RoutineProgram, SemanticError};
use crate::{
	Angle, KrausChannel, NumericalOperator, QuantumPayload,
	classical::{FloatWidth, ScalarType, ScalarValue},
	matrix,
	ssa::{InstructionKind, Type},
};
use std::{collections::BTreeMap, sync::Arc};

mod storage;
pub(in crate::ssa) use storage::replay_bytes;
#[cfg(test)]
mod tests;

/// External values for one candidate.
///
/// Scalar and exact angle indices share a
/// namespace. Quantum payloads use a separate namespace. Passing this bank
/// into verification binds its immutable contents to the resulting snapshot.
#[derive(Clone, Debug, Default)]
pub struct Captures {
	pub scalars: Arc<[ScalarValue]>,
	pub exact: Arc<BTreeMap<usize, Angle>>,
	pub quantum: Arc<BTreeMap<usize, QuantumPayload>>,
}

// Three Arc headers and two empty map objects. No scalar cells.
pub(in crate::ssa) const EMPTY_BYTES: usize = size_of::<[usize; 6]>()
	+ size_of::<BTreeMap<usize, Angle>>()
	+ size_of::<BTreeMap<usize, QuantumPayload>>();

#[derive(Debug)]
pub(in crate::ssa) struct BoundCandidate {
	program: RoutineProgram,
	captures: Captures,
	capture_bytes: usize,
}

impl BoundCandidate {
	/// Retained heap charge excluding the SSA candidate and temporary storage.
	pub const fn capture_bytes(&self) -> usize {
		self.capture_bytes
	}
	pub const fn program(&self) -> &RoutineProgram {
		&self.program
	}
	pub const fn captures(&self) -> &Captures {
		&self.captures
	}

	/// Distinct capture keys, with the signs for a raw control prefix.
	/// A coherent matrix always has an empty prefix here.
	pub fn matrices(&self) -> impl Iterator<Item = (usize, &NumericalOperator, &[bool])> {
		self.captures
			.quantum
			.iter()
			.filter_map(|(&index, payload)| match payload {
				QuantumPayload::Matrix {
					matrix,
					control_states,
				} => Some((index, matrix, control_states.as_ref())),
				QuantumPayload::Channel(_) => None,
			})
	}

	pub fn channels(&self) -> impl Iterator<Item = (usize, &KrausChannel)> {
		self.captures
			.quantum
			.iter()
			.filter_map(|(&index, payload)| match payload {
				QuantumPayload::Channel(channel) => Some((index, channel)),
				QuantumPayload::Matrix { .. } => None,
			})
	}
}

pub(in crate::ssa) fn scalar_span(
	program: &RoutineProgram,
	index: usize,
) -> Option<crate::SourceSpan> {
	program
		.blocks
		.iter()
		.flat_map(|block| &block.instructions)
		.find_map(|item| match item.kind {
			InstructionKind::Capture { index: used, .. } if used == index => item.span,
			_ => None,
		})
}

/// Consume the actual inputs together so a later verifier cannot mutate
/// the candidate or replace a capture without discarding these checks.
/// The table and CFG already have an allowance. Charge only the bank and
/// its peak scratch here. Each coherent admission costs one Gram product
/// (16 × d³), regardless of repeat count or reachability.
pub(in crate::ssa) fn bind(
	program: RoutineProgram,
	captures: Captures,
	remaining: CompileLimits,
	matrix_work: usize,
) -> Result<BoundCandidate, SemanticError> {
	let scalar_span = |index| scalar_span(&program, index);
	for item in program.blocks.iter().flat_map(|block| &block.instructions) {
		if let InstructionKind::Payload { capture } = item.kind
			&& captures
				.quantum
				.get(&capture)
				.is_none_or(|payload| !payload.accepts_width(item.linear_operands.len()))
		{
			return Err(SemanticError::invalid(format!(
				"missing or wrong-width payload {capture}"
			))
			.at(item.span));
		}
		if let InstructionKind::Capture { index, ty } = &item.kind
			&& captures
				.scalars
				.get(*index)
				.is_none_or(|value| *ty != Type::Scalar(value.ty()))
		{
			return Err(SemanticError::invalid(format!(
				"missing or mistyped scalar capture {index}"
			))
			.at(item.span));
		}
	}
	let capture_bytes = captures.admit_storage(remaining.storage_bytes, scalar_span)?;
	check_matrices(
		&program,
		&captures,
		capture_bytes,
		remaining.storage_bytes,
		matrix_work,
	)?;
	captures.check_exact(scalar_span)?;
	Ok(BoundCandidate {
		program,
		captures,
		capture_bytes,
	})
}

impl Captures {
	pub(crate) fn admit_storage(
		&self,
		limit: usize,
		span: impl Fn(usize) -> Option<crate::SourceSpan>,
	) -> Result<usize, SemanticError> {
		storage::retained(self, limit, span)
	}

	/// Call after admitting the bank and its evaluation scratch.
	pub(crate) fn check_exact(
		&self,
		scalar_span: impl Fn(usize) -> Option<crate::SourceSpan>,
	) -> Result<(), SemanticError> {
		// Check every supplied source once, even if a rewrite removed its last use.
		for (&index, angle) in self.exact.iter() {
			let actual = self
				.scalars
				.get(index)
				.filter(|scalar| scalar.ty() == ScalarType::Float(FloatWidth::F64))
				.and_then(|scalar| scalar.to_f64().ok());
			let expected = angle.evaluate(&BTreeMap::new());
			if !matches!((actual, expected), (Some(value), Ok(radians)) if value.to_bits() == radians.to_bits())
			{
				return Err(
					SemanticError::invalid(format!("invalid angle capture {index}"))
						.at(scalar_span(index)),
				);
			}
		}
		Ok(())
	}
}

// A raw matrix has a control prefix. A channel consumes only targets.
impl QuantumPayload {
	pub(crate) fn accepts_width(&self, operands: usize) -> bool {
		match self {
			Self::Matrix {
				matrix,
				control_states,
			} => operands.checked_sub(control_states.len()) == Some(matrix.num_qubits()),
			Self::Channel(channel) => channel.num_qubits() == operands,
		}
	}
}
fn check_matrices(
	program: &RoutineProgram,
	captures: &Captures,
	capture_bytes: usize,
	storage_bytes: usize,
	mut matrix_work: usize,
) -> Result<(), SemanticError> {
	for routine in &program.routines {
		let RoutineBody::Coherent(body) = &routine.body else {
			continue;
		};
		for item in &body.instructions {
			let CoherentOperation::Matrix { capture, admission } = item.operation else {
				continue;
			};
			// Coherent controls occupy the suffix, with their signs stored
			// only on the instruction. A raw effect uses a control prefix.
			let targets = item
				.linear_operands
				.len()
				.checked_sub(item.modifiers.controls.len());
			let Some(QuantumPayload::Matrix {
				matrix,
				control_states,
			}) = captures.quantum.get(&capture)
			else {
				return Err(
					SemanticError::invalid(format!("expected matrix capture {capture}"))
						.at(item.span),
				);
			};
			if !control_states.is_empty() || targets != Some(matrix.num_qubits()) {
				return Err(SemanticError::invalid(format!(
					"invalid coherent matrix operands for capture {capture}"
				))
				.at(item.span));
			}
			let work = matrix
				.dimension()
				.checked_pow(3)
				.and_then(|cube| cube.checked_mul(16))
				.ok_or_else(|| {
					SemanticError::budget("matrix admission work overflow").at(item.span)
				})?;
			matrix_work = matrix_work
				.checked_sub(work)
				.ok_or_else(|| SemanticError::budget("matrix admission work").at(item.span))?;
			// Numerical admission applies to this use only. Never call
			// admit_unitary, which would change native kernel selection.
			let policy = storage::gram_policy(matrix, capture_bytes, storage_bytes)
				.map_err(|error| error.at(item.span))?;
			let checked = matrix
				.check_unitary(admission.tolerance, policy)
				.map_err(|error| {
					match error {
						matrix::Error::Budget(reason) => SemanticError::budget(reason),
						_ => SemanticError::invalid(format!("matrix capture {capture}: {error}")),
					}
					.at(item.span)
				})?;
			if checked.residual.to_bits() != admission.residual.to_bits() {
				return Err(SemanticError::invalid(format!(
					"incorrect residual for matrix capture {capture}"
				))
				.at(item.span));
			}
		}
	}

	Ok(())
}
