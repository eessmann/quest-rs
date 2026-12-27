//! The program construction entrypoint shares the text frontend's typed semantics.
mod capture;
mod import;
pub use capture::{AngleCapture, CapturedAngle, capture_angle};

use crate::{Constructed, LanguageError, OracleFragment, Program};
use quest_language::{
	SourceMap,
	semantic::{
		CompileLimits,
		builder::{self, GateDefinition},
	},
};
use std::ops::{Deref, DerefMut};

/// Construct classical control flow and immutable quantum payloads in one program.
#[derive(Debug)]
pub struct ProgramBuilder {
	semantic: builder::Builder,
	origins: Vec<std::sync::Arc<crate::BoundRegion>>,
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
		let typed = self.semantic.finish(CompileLimits::default())?;
		Program::from_template(typed, self.bank.scalars, SourceMap::default(), Vec::new())
			.with_angle_captures(self.bank.exact)
			.with_quantum_payloads(self.bank.quantum)
			.with_oracles(self.bank.oracles)
			.map(|program| program.with_embedded_origins(self.origins))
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
		self.origins.push(std::sync::Arc::new(region));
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
