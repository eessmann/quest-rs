//! The program construction entrypoint shares the text frontend's typed semantics.
mod capture;
mod import;
#[cfg(test)]
mod tests;
pub use capture::{AngleCapture, CapturedAngle, capture_angle};

use crate::{Constructed, LanguageError, OracleFragment, Program, structured::source::Invocation};
use quest_language::{
	SourceMap,
	semantic::{
		CompileLimits,
		builder::{self, GateDefinition},
	},
	ssa::Captures,
};
use std::{
	collections::BTreeMap,
	ops::{Deref, DerefMut},
	sync::Arc,
};

// Move both maps without copying their values. Allocating the immutable
// scalar slice overlaps the old vector until all its elements have moved.
// The complete bank and its verification scratch are admitted at linkage.
fn freeze(
	bank: builder::CaptureBank,
	limits: CompileLimits,
) -> Result<(Captures, BTreeMap<usize, OracleFragment>), LanguageError> {
	let scalar_bytes = size_of_val(bank.scalars.as_slice());
	let peak = bank
		.scalars
		.capacity()
		.checked_mul(size_of::<quest_language::classical::ScalarValue>())
		.and_then(|n| n.checked_add(scalar_bytes))
		// Strong and weak reference counts for each of the three Arcs.
		.and_then(|n| n.checked_add(size_of::<[usize; 6]>()))
		.and_then(|n| n.checked_add(size_of_val(&bank.exact)))
		.and_then(|n| n.checked_add(size_of_val(&bank.quantum)));
	if peak.is_none_or(|bytes| bytes > limits.storage_bytes) {
		return Err(LanguageError::Budget("capture publication"));
	}
	let captures = Captures {
		scalars: bank.scalars.into(),
		exact: bank.exact.into(),
		quantum: bank.quantum.into(),
	};
	Ok((captures, bank.oracles))
}

/// Construct classical control flow and immutable quantum payloads in one program.
#[derive(Debug)]
pub struct ProgramBuilder {
	semantic: builder::Builder,
	origins: Vec<Arc<crate::BoundRegion>>,
	bank: builder::CaptureBank,
}
impl ProgramBuilder {
	/// # Errors
	/// Rejects exhaustion of checked program identities.
	pub fn new() -> Result<Self, LanguageError> {
		Ok(Self {
			semantic: builder::Builder::new()?,
			origins: Vec::new(),
			bank: builder::CaptureBank::default(),
		})
	}
	/// Bind a captured immutable oracle once and return its builder-owned definition.
	/// # Errors
	/// Rejects invalid declarations; verification checks payload identity and arity.
	pub fn oracle(
		&mut self,
		name: &str,
		fragment: OracleFragment,
	) -> Result<GateDefinition, LanguageError> {
		let index = self.bank.oracles.len();
		let definition = self.semantic.oracle(name, fragment.num_qubits(), index)?;
		self.bank.oracles.insert(index, fragment);
		Ok(definition)
	}
	/// Bind an explicit exact angle or an opaque floating value exactly once.
	/// # Errors
	/// Rejects nonfinite values, unbound source obligations, and expression limits.
	pub fn angle(
		&mut self,
		value: impl crate::AngleCapture,
	) -> Result<builder::Expr<builder::Float<64>>, LanguageError> {
		let value = crate::capture_angle(value)?;
		let index = self.bank.scalars.len();
		let capture = self.semantic.capture(index)?;
		if let Some(exact) = value.exact() {
			self.bank.exact.insert(index, exact.clone());
		}
		self.bank.scalars.push(value.scalar());
		Ok(capture)
	}
	/// Embed an immutable numerical matrix with explicit signed controls.
	/// Targets and controls must be scalar quantum places; index register handles explicitly.
	/// # Errors
	/// Rejects dimensional mismatch, invalid control states, and foreign operands.
	pub fn matrix(
		&mut self,
		matrix: crate::NumericalOperator,
		targets: &[builder::Qubit],
		controls: &[(builder::Qubit, bool)],
	) -> Result<(), LanguageError> {
		if matrix.num_qubits() != targets.len() {
			return Err(crate::Error::MatrixDimension.into());
		}
		let capture = self.bank.quantum.len();
		let operands = controls
			.iter()
			.map(|(q, _)| q.clone())
			.chain(targets.iter().cloned())
			.collect::<Vec<_>>();
		self.semantic.payload(capture, &operands)?;
		self.bank.quantum.insert(
			capture,
			crate::QuantumPayload::Matrix {
				matrix,
				control_states: controls.iter().map(|(_, state)| *state).collect(),
			},
		);
		Ok(())
	}
	/// Embed a completeness-checked channel as an irreversible SSA effect.
	/// Every target is a scalar quantum place, not an unindexed multi-qubit register.
	/// # Errors
	/// Rejects dimension, completeness, budget, and operand failures.
	pub fn channel(
		&mut self,
		kraus: Vec<crate::NumericalOperator>,
		targets: &[builder::Qubit],
		tolerance: f64,
		policy: crate::MatrixPolicy,
	) -> Result<(), LanguageError> {
		let channel = crate::KrausChannel::new(kraus, tolerance, policy)?;
		if channel.num_qubits() != targets.len() {
			return Err(crate::Error::MatrixDimension.into());
		}
		let capture = self.bank.quantum.len();
		self.semantic.payload(capture, targets)?;
		self.bank
			.quantum
			.insert(capture, crate::QuantumPayload::Channel(channel));
		Ok(())
	}
	/// Consume construction through the same checker used for source admission.
	/// # Errors
	/// Rejects type, control-flow, effect, alias, and resource violations.
	pub fn finish(self) -> Result<Program<Constructed>, LanguageError> {
		let limits = CompileLimits::default();
		let typed = self.semantic.finish(limits)?;
		let (captures, oracles) = freeze(self.bank, limits)?;
		Program::from_captures(typed, captures, SourceMap::default(), Vec::new())
			.with_oracles(oracles)
			.map(|program| program.with_embedded_origins(self.origins))
	}

	// The public finish moves to this publication together with the
	// consuming compiler stages. Only the source retains finite origins.
	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "awaits the consuming stage switch")
	)]
	pub(crate) fn into_invocation(
		self,
		limits: CompileLimits,
	) -> Result<(Invocation, Vec<Arc<crate::BoundRegion>>), LanguageError> {
		let (captures, _) = freeze(self.bank, limits)?;
		let invocation = Invocation::structured(
			self.semantic,
			&captures,
			SourceMap::default(),
			Vec::new(),
			limits,
		)?;
		Ok((invocation, self.origins))
	}
}
impl Deref for ProgramBuilder {
	type Target = builder::Builder;
	fn deref(&self) -> &Self::Target {
		&self.semantic
	}
}
impl DerefMut for ProgramBuilder {
	fn deref_mut(&mut self) -> &mut Self::Target {
		&mut self.semantic
	}
}

impl ProgramBuilder {
	/// Embed a specialized finite region over typed quantum and bit operands.
	/// Exact captures, signed controls, phase, matrices, channels and feedback enter
	/// the same SSA admission as surrounding structured statements.
	/// # Errors
	/// Rejects foreign handles, incompatible types or dimensions, and configured construction limits.
	pub fn region(
		&mut self,
		region: crate::BoundRegion,
		qubits: &[builder::Qubit],
		bits: &[builder::Local<builder::Bit<1>>],
	) -> Result<(), LanguageError> {
		if qubits.len() != region.num_qubits() || bits.len() != region.num_bits() {
			return Err(crate::Error::MatrixDimension.into());
		}
		self.append_target_instructions(region.instructions(), qubits, bits)?;
		self.origins.push(Arc::new(region));
		Ok(())
	}
	pub(crate) fn append_target_instructions(
		&mut self,
		instructions: &[crate::Instruction],
		qubits: &[builder::Qubit],
		bits: &[builder::Local<builder::Bit<1>>],
	) -> Result<(), LanguageError> {
		Ok(self
			.semantic
			.append_instructions(&mut self.bank, instructions, qubits, bits)?)
	}
}

// The dependency list applies to precisely the snapshot of this whole import.
pub struct WholeOrigin {
	snapshot: quest_language::ssa::SnapshotId,
	input: Arc<crate::BoundRegion>,
}
impl WholeOrigin {
	pub(crate) const fn snapshot(&self) -> quest_language::ssa::SnapshotId {
		self.snapshot
	}
	pub(crate) const fn input(&self) -> &Arc<crate::BoundRegion> {
		&self.input
	}
}
