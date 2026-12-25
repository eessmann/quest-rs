//! Whole-unitary lazy replay trait and reference evaluator.
use super::descriptor::{
	EncodingDescriptor, EncodingErrors, fingerprint, flagged_descriptor, identity_word,
	shift_identity,
};
use super::gate::{ReplayGate, ReplayKind};
use crate::matching::{admit, bit};
use crate::structured::{StructuredStencilEncoding, TensorShiftEncoding};
use crate::{Complex64, Error, NumericalPolicy, OracleFragment, Result};

/// Owning replay source. Implementations retain their recipes and stream bounded primitives.
///
/// The descriptor binds both operator provenance and the complete unitary construction,
/// including failure and padding sectors. Replay must agree with that immutable contract.
///
/// Every encoding says what its reference is. An encoding that forgot to would otherwise
/// check its gate stream against itself, and no test would notice:
/// ```compile_fail,E0046
/// use quest_qsvt::Result;
/// use quest_qsvt::replay::{EncodingDescriptor, ReplayEncoding, ReplayGate};
/// use quest_qsvt::structured::TensorShiftEncoding;
/// #[derive(Clone, Debug)]
/// struct NoReference(TensorShiftEncoding);
/// impl ReplayEncoding for NoReference {
///     fn descriptor(&self) -> Result<EncodingDescriptor> {
///         self.0.descriptor()
///     }
///     fn retained_bytes(&self) -> Result<usize> {
///         self.0.retained_bytes()
///     }
///     fn visit_replay(
///         &self,
///         adjoint: bool,
///         visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
///     ) -> Result<()> {
///         self.0.visit_replay(adjoint, visitor)
///     }
/// }
/// ```
pub trait ReplayEncoding: Clone + std::fmt::Debug {
	/// # Errors
	/// Rejects descriptor derivation or accounting failures.
	fn descriptor(&self) -> Result<EncodingDescriptor>;
	/// # Errors
	/// Rejects integer storage-accounting overflow.
	fn retained_bytes(&self) -> Result<usize>;
	/// # Errors
	/// Propagates source and visitor errors; stops immediately on visitor failure.
	fn visit_replay(
		&self,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<()>;
	/// Whole-unitary scalar reference on one register of the source's own width.
	/// An encoding with a direct kernel runs it here, so that the kernel and the gate
	/// stream can check each other. One without calls [`replay_reference`], which has
	/// no such independence.
	/// # Errors
	/// Rejects shape, storage and nonfinite amplitudes, and propagates replay failures.
	fn apply_reference(
		&self,
		block: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()>;
	/// Compatibility adapter with bounded conventional circuit storage.
	/// # Errors
	/// Rejects gate count/storage overflow and compiler admission failures.
	fn replay_oracle(&self, policy: NumericalPolicy) -> Result<OracleFragment> {
		let descriptor = self.descriptor()?;
		descriptor.validate()?;
		let mut count = 0usize;
		self.visit_replay(false, &mut |_| {
			count = count
				.checked_add(1)
				.ok_or(Error::Budget("owned replay count"))?;
			Ok(())
		})?;
		crate::replay::oracle_from_replay(
			descriptor.layout.num_qubits,
			count,
			self.retained_bytes()?,
			policy,
			|visitor| self.visit_replay(false, visitor),
		)
	}
	/// Replay under signed controls and caller-selected physical operands.
	/// # Errors
	/// Rejects malformed or overlapping operands and propagates visitor errors.
	fn visit_mapped_replay(
		&self,
		targets: &[usize],
		outer_mask: usize,
		outer_value: usize,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<()> {
		validate_mapping(
			self.descriptor()?.layout.num_qubits,
			targets,
			outer_mask,
			outer_value,
		)?;
		self.visit_replay(adjoint, &mut |gate| {
			visitor(gate.mapped(targets, outer_mask, outer_value)?)
		})
	}
}
/// The reference of an encoding that has no direct kernel: its own gates, replayed over
/// the block. It cannot find an error in the gate stream.
/// # Errors
/// Rejects shape, storage and nonfinite amplitudes, and propagates replay failures.
pub fn replay_reference(
	encoding: &impl ReplayEncoding,
	block: &mut [Complex64],
	adjoint: bool,
	policy: NumericalPolicy,
) -> Result<()> {
	admit_state(
		block,
		encoding.descriptor()?.layout.num_qubits,
		encoding.retained_bytes()?,
		policy,
	)?;
	encoding.visit_replay(adjoint, &mut |gate| apply_gate(block, gate))?;
	require_finite(block)
}
impl ReplayEncoding for TensorShiftEncoding {
	fn descriptor(&self) -> Result<EncodingDescriptor> {
		let dimension = bit(self.num_qubits())?;
		let source = self.cached_source_identity();
		let mut result = flagged_descriptor(
			self.num_qubits(),
			dimension
				.checked_sub(1)
				.ok_or(Error::Budget("shift layout"))?,
			dimension,
			dimension,
			1.0,
			source,
			fingerprint([0x5348_4946_545f_5631, shift_identity(self)?]),
		)?;
		result.errors = EncodingErrors {
			preparation: Some(0.0),
			encoding: Some(0.0),
			binary64_parameters: false,
		};
		Ok(result)
	}
	fn retained_bytes(&self) -> Result<usize> {
		self.retained_bytes()
	}
	fn apply_reference(
		&self,
		block: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		replay_reference(self, block, adjoint, policy)
	}
	fn visit_replay(
		&self,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<()> {
		self.visit_gates(adjoint, visitor)
	}
}

impl ReplayEncoding for StructuredStencilEncoding {
	fn descriptor(&self) -> Result<EncodingDescriptor> {
		let dimension = bit(self.system_qubits())?;
		let mut ordered = fingerprint([identity_word(self.system_qubits())?]);
		for term in self.terms() {
			ordered = fingerprint([
				ordered,
				term.weight().re.to_bits(),
				term.weight().im.to_bits(),
				shift_identity(term.shift())?,
			]);
		}
		let source = self.cached_source_identity();
		flagged_descriptor(
			self.num_qubits(),
			dimension
				.checked_sub(1)
				.and_then(|m| m.checked_mul(2))
				.ok_or(Error::Budget("stencil layout"))?,
			dimension,
			dimension,
			self.normalization().get(),
			source,
			fingerprint([
				0x5354_454e_4349_4c31,
				ordered,
				self.beta().to_bits(),
				identity_word(self.num_colors())?,
			]),
		)
	}
	fn retained_bytes(&self) -> Result<usize> {
		self.retained_bytes()
	}
	fn apply_reference(
		&self,
		block: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		replay_reference(self, block, adjoint, policy)
	}
	fn visit_replay(
		&self,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<()> {
		self.visit_gates(adjoint, visitor)
	}
}
pub fn validate_mapping(width: usize, targets: &[usize], mask: usize, value: usize) -> Result<()> {
	if targets.len() != width || value & !mask != 0 {
		return Err(Error::Encoding("owned replay mapping"));
	}
	let mut occupied = mask;
	for &target in targets {
		let bit = bit(target)?;
		if occupied & bit != 0 {
			return Err(Error::Encoding("owned replay operand overlap"));
		}
		occupied |= bit;
	}
	Ok(())
}
pub fn admit_state(
	state: &[Complex64],
	width: usize,
	retained: usize,
	policy: NumericalPolicy,
) -> Result<()> {
	if state.len() != bit(width)? {
		return Err(Error::Encoding("owned replay state shape"));
	}
	admit(
		state
			.len()
			.checked_mul(size_of::<Complex64>())
			.and_then(|b| b.checked_add(retained))
			.ok_or(Error::Budget("owned replay state storage"))?,
		policy,
	)?;
	require_finite(state)
}
pub fn require_finite(state: &[Complex64]) -> Result<()> {
	if state.iter().any(|z| !z.re.is_finite() || !z.im.is_finite()) {
		return Err(Error::NonFinite);
	}
	Ok(())
}
/// Hadamard on the single bit `mask`, for the direct reference kernels.
#[allow(
	clippy::arithmetic_side_effects,
	reason = "Finite binary64 butterfly over disjoint halves of an admitted register"
)]
pub fn hadamard(state: &mut [Complex64], mask: usize) {
	for pair in state.chunks_exact_mut(mask.saturating_mul(2).max(1)) {
		let (low, high) = pair.split_at_mut(mask);
		for (a, b) in low.iter_mut().zip(high) {
			(*a, *b) = (
				(*a + *b) * std::f64::consts::FRAC_1_SQRT_2,
				(*a - *b) * std::f64::consts::FRAC_1_SQRT_2,
			);
		}
	}
}
#[allow(
	clippy::arithmetic_side_effects,
	reason = "Whole-register bounded finite binary64 reference kernels"
)]
pub fn apply_gate(state: &mut [Complex64], gate: ReplayGate) -> Result<()> {
	if gate.control_value & !gate.control_mask != 0 || gate.control_mask >= state.len() {
		return Err(Error::Encoding("owned replay controls"));
	}
	if let ReplayKind::Phase(angle) = gate.kind {
		if !angle.is_finite() || gate.target.is_some() {
			return Err(Error::Encoding("owned replay scalar phase"));
		}
		let phase = Complex64::from_polar(1.0, angle);
		for (i, z) in state.iter_mut().enumerate() {
			if i & gate.control_mask == gate.control_value {
				*z *= phase;
			}
		}
		return Ok(());
	}
	let target = bit(gate.target.ok_or(Error::Encoding("owned replay target"))?)?;
	if target >= state.len() || target & gate.control_mask != 0 {
		return Err(Error::Encoding("owned replay target overlap"));
	}
	for low in 0..state.len() {
		if low & target != 0 || low & gate.control_mask != gate.control_value {
			continue;
		}
		let high = low | target;
		let a = *state
			.get(low)
			.ok_or(Error::Encoding("owned replay index"))?;
		let b = *state
			.get(high)
			.ok_or(Error::Encoding("owned replay index"))?;
		let (x, y) = match gate.kind {
			ReplayKind::H => (
				(a + b) * std::f64::consts::FRAC_1_SQRT_2,
				(a - b) * std::f64::consts::FRAC_1_SQRT_2,
			),
			ReplayKind::X => (b, a),
			ReplayKind::Ry(angle) => {
				if !angle.is_finite() {
					return Err(Error::NonFinite);
				}
				let (s, c) = (0.5 * angle).sin_cos();
				(a * c - b * s, a * s + b * c)
			}
			ReplayKind::Phase(_) => return Err(Error::Encoding("owned replay primitive")),
		};
		*state
			.get_mut(low)
			.ok_or(Error::Encoding("owned replay index"))? = x;
		*state
			.get_mut(high)
			.ok_or(Error::Encoding("owned replay index"))? = y;
	}
	Ok(())
}
