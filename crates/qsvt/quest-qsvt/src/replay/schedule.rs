//! Owned QSVT schedules over general replayable encodings, without expanded circuits.
use crate::transform::StandardConvention;
use crate::{Complex64, Error, NumericalPolicy, Result, canonical};
use quest_qsp::{PhaseSequence, WxSymmetric};
use std::ops::{Div, Mul, Neg};

/// One semantic operation interpreted against the separately prepared source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformStep {
	/// Unconditional Hadamard on the response bit.
	Hadamard,
	/// Unconditional Z rotation on the response bit.
	ResponseRotation(f64),
	/// Projector rotation exp(i angle (2 Pi - I) ⊗ Z), with Z on the response.
	Projector { left: bool, angle: f64 },
	/// One application of the source U or U adjoint on both response states.
	Oracle { adjoint: bool },
}
impl TransformStep {
	/// Phases are stored in product order. In application order, start on the
	/// right projector, alternating U to reach the left and U† to return.
	pub(crate) fn standard(
		phases: &[f64],
		readout: f64,
	) -> impl DoubleEndedIterator<Item = Self> + '_ {
		let rotations = phases.iter().rev().enumerate().flat_map(|(index, &angle)| {
			let left = !index.is_multiple_of(2);
			let query = (index != 0).then_some(Self::Oracle { adjoint: !left });
			query.into_iter().chain([Self::Projector { left, angle }])
		});
		std::iter::once(Self::Hadamard)
			.chain(rotations)
			.chain([Self::ResponseRotation(readout), Self::Hadamard])
	}
	const fn adjoint(self) -> Self {
		match self {
			Self::Hadamard => Self::Hadamard,
			Self::ResponseRotation(angle) => Self::ResponseRotation(-angle),
			Self::Projector { left, angle } => Self::Projector {
				left,
				angle: -angle,
			},
			Self::Oracle { adjoint } => Self::Oracle { adjoint: !adjoint },
		}
	}
}
/// Heap storage of one frozen phase vector: its elements, `Vec` header and `Arc` counts.
pub(super) fn payload_bytes(capacity: usize) -> Result<usize> {
	capacity
		.checked_mul(size_of::<f64>())
		.and_then(|n| n.checked_add(size_of::<Vec<f64>>()))
		.and_then(|n| n.checked_add(size_of::<[usize; 2]>()))
		.ok_or(Error::Budget("QSVT phase storage"))
}
/// Compact immutable QSVT phase schedule, independent of the full sparse source.
///
/// Only a compact encoding descriptor and the actual projector phases are retained.
/// Coherent oracle steps are generated lazily, including the adjoint orientation.
#[derive(Clone, Debug)]
pub struct TransformSchedule {
	pub(super) descriptor: crate::replay::EncodingDescriptor,
	pub(super) phases: std::sync::Arc<Vec<f64>>,
	readout: f64,
	conversion_roundoff: f64,
	projector_response_bound: Option<f64>,
}
impl TransformSchedule {
	/// Convert Wx phases using the shared convention algorithm, owning no source records.
	/// # Errors
	/// Rejects descriptor, input/conversion/output capacity and response-width budgets.
	pub fn from_phase_sequence(
		descriptor: crate::replay::EncodingDescriptor,
		sequence: PhaseSequence<WxSymmetric>,
		policy: NumericalPolicy,
	) -> Result<Self> {
		descriptor.validate()?;
		crate::matching::bit(
			descriptor
				.layout
				.num_qubits
				.checked_add(1)
				.ok_or(Error::Budget("QSVT response width"))?,
		)?;
		admit_phase_conversion(&sequence, policy)?;
		let degree = sequence.degree();
		let converted = WxSymmetric::projector_phases(&sequence);
		let live = payload_bytes(sequence.values().len())?
			.checked_add(sequence.retained_bytes()?)
			.and_then(|n| n.checked_add(converted.retained_bytes().ok()?))
			.and_then(|n| n.checked_add(size_of::<Self>()))
			.ok_or(Error::Budget("QSVT live converted capacity"))?;
		crate::matching::admit(live, policy)?;
		drop(sequence);
		let readout = f64::from(
			u32::try_from(degree.saturating_sub(1) % 4)
				.map_err(|_| Error::Budget("readout phase"))?,
		)
		.mul(std::f64::consts::PI)
		.neg();
		let mut phases = crate::matching::reserve(converted.values().len())?;
		let peak = payload_bytes(phases.capacity())?
			.checked_add(converted.retained_bytes()?)
			.and_then(|n| n.checked_add(size_of::<Self>()))
			.ok_or(Error::Budget("QSVT converted phase capacity"))?;
		crate::matching::admit(peak, policy)?;
		phases.extend_from_slice(converted.values());
		let mut result = Self::from_parts(descriptor, phases, readout, policy)?;
		result.conversion_roundoff = converted.roundoff_estimate();
		Ok(result)
	}
	/// Copy the exact independently certified projector payload and scalar response attestation.
	/// The caller retains the full certificate/provenance separately. One admission,
	/// before allocating, charges that certificate and the finished schedule.
	/// # Errors
	/// Rejects the source contract and concurrent storage admission.
	#[cfg(feature = "certification")]
	pub fn from_certified_projector(
		descriptor: crate::replay::EncodingDescriptor,
		certificate: &quest_qsp::certification::CertifiedProjectorPhases,
		policy: NumericalPolicy,
	) -> Result<Self> {
		// The borrowed certificate stays live beside the one new phase vector.
		let live = payload_bytes(certificate.values().len())?
			.checked_add(size_of::<Self>())
			.and_then(|n| n.checked_add(certificate.retained_bytes().ok()?))
			.ok_or(Error::Budget("QSVT certified phase storage"))?;
		crate::matching::admit(live, policy)?;
		let mut phases = crate::matching::reserve(certificate.values().len())?;
		phases.extend_from_slice(certificate.values());
		let mut result = Self::freeze(descriptor, phases, certificate.readout_phase())?;
		result.projector_response_bound = Some(certificate.response_bound().upper_f64());
		Ok(result)
	}
	/// Freeze an explicitly supplied rounded projector phase payload.
	/// This constructor carries no independent response certificate.
	///
	/// # Errors
	/// Rejects descriptor/phase/width invariants, retained capacities and storage limits.
	pub fn from_parts(
		descriptor: crate::replay::EncodingDescriptor,
		phases: Vec<f64>,
		readout: f64,
		policy: NumericalPolicy,
	) -> Result<Self> {
		let bytes = payload_bytes(phases.capacity())?
			.checked_add(size_of::<Self>())
			.ok_or(Error::Budget("QSVT phase storage"))?;
		crate::matching::admit(bytes, policy)?;
		Self::freeze(descriptor, phases, readout)
	}
	/// Check the invariants of an already admitted payload, then own it.
	fn freeze(
		descriptor: crate::replay::EncodingDescriptor,
		phases: Vec<f64>,
		readout: f64,
	) -> Result<Self> {
		descriptor.validate()?;
		if phases.is_empty() || phases.iter().any(|p| !p.is_finite()) || !readout.is_finite() {
			return Err(Error::Encoding("invalid QSVT projector payload"));
		}
		crate::matching::bit(
			descriptor
				.layout
				.num_qubits
				.checked_add(1)
				.ok_or(Error::Budget("QSVT response width"))?,
		)?;
		Ok(Self {
			descriptor,
			phases: std::sync::Arc::new(phases),
			readout,
			conversion_roundoff: 0.0,
			projector_response_bound: None,
		})
	}
	/// Scalar source metadata; no coefficient or completed permutation table is retained.
	#[must_use]
	pub const fn descriptor(&self) -> &crate::replay::EncodingDescriptor {
		&self.descriptor
	}
	/// Actual rounded projector phases in product order.
	#[must_use]
	pub fn values(&self) -> &[f64] {
		&self.phases
	}
	/// Actual response readout angle.
	#[must_use]
	pub const fn readout_phase(&self) -> f64 {
		self.readout
	}
	/// Polynomial query degree.
	#[must_use]
	pub fn degree(&self) -> usize {
		self.phases.len().saturating_sub(1)
	}
	/// Response bit is above the complete source register.
	/// # Errors
	/// Rejects response width overflow.
	pub fn num_qubits(&self) -> Result<usize> {
		self.descriptor
			.layout
			.num_qubits
			.checked_add(1)
			.ok_or(Error::Budget("QSVT response width"))
	}
	/// Diagnostic conversion estimate; zero when phases were supplied directly.
	#[must_use]
	pub const fn conversion_roundoff_estimate(&self) -> f64 {
		self.conversion_roundoff
	}
	/// Uniform response-bound attestation carried from the exact owned certificate.
	/// This scalar attestation does not retain the full certificate or its source polynomial.
	#[must_use]
	pub const fn projector_response_bound(&self) -> Option<f64> {
		self.projector_response_bound
	}
	/// Exact retained phase capacity plus schedule/Arc metadata, excluding allocator bookkeeping.
	/// # Errors
	/// Rejects integer accounting overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		payload_bytes(self.phases.capacity())?
			.checked_add(size_of::<Self>())
			.ok_or(Error::Budget("QSVT phase storage"))
	}
	/// Prepare the normalized input in the success sector, and return it with its norm.
	/// Input coordinates follow the right projector; the response bit is clean.
	/// # Errors
	/// Rejects the input's length, a zero or nonfinite norm, and a state that does not
	/// fit the policy beside this schedule.
	pub fn input_state(
		&self,
		input: &[Complex64],
		policy: NumericalPolicy,
	) -> Result<(Vec<Complex64>, f64)> {
		if input.len() != self.descriptor.cols {
			return Err(Error::Encoding("QSVT input dimension"));
		}
		let norm = input.iter().fold(0.0_f64, |n, z| n.hypot(z.norm()));
		if !norm.is_finite() || norm <= 0.0 {
			return Err(Error::Encoding("QSVT input norm"));
		}
		let length = crate::matching::bit(self.num_qubits()?)?;
		let live = length
			.checked_mul(size_of::<Complex64>())
			.and_then(|n| n.checked_add(self.retained_bytes().ok()?))
			.ok_or(Error::Budget("QSVT input state"))?;
		crate::matching::admit(live, policy)?;
		let space = self
			.descriptor
			.right
			.logical_space::<crate::encoding::Right>(self.descriptor.layout.num_qubits, policy)?;
		let mut state = crate::matching::reserve(length)?;
		state.resize(length, Complex64::new(0.0, 0.0));
		for (logical, value) in input.iter().enumerate() {
			*space
				.coordinate_at(logical)
				.and_then(|physical| state.get_mut(physical))
				.ok_or(Error::Encoding("QSVT input coordinate"))? = value.div(norm);
		}
		Ok((state, norm))
	}
	/// Read the unnormalized result from the success sector; failure amplitude is ignored.
	/// An even degree maps right to right, so its output is read through the right
	/// projector. An odd degree is read through the left one.
	/// # Errors
	/// Rejects a state of another width and output allocation failure.
	pub fn success_amplitudes(&self, state: &[Complex64]) -> Result<Vec<Complex64>> {
		if state.len() != crate::matching::bit(self.num_qubits()?)? {
			return Err(Error::Encoding("QSVT output state shape"));
		}
		let output = if self.degree().is_multiple_of(2) {
			&self.descriptor.right
		} else {
			&self.descriptor.left
		};
		let space = output.logical_space::<crate::encoding::Left>(
			self.descriptor.layout.num_qubits,
			NumericalPolicy::default(),
		)?;
		let mut amplitudes = crate::matching::reserve(space.logical_dimension())?;
		for logical in 0..space.logical_dimension() {
			amplitudes.push(
				*space
					.coordinate_at(logical)
					.and_then(|physical| state.get(physical))
					.ok_or(Error::Encoding("QSVT output coordinate"))?,
			);
		}
		Ok(amplitudes)
	}
	/// Visit one source query between each pair of consecutive projector rotations.
	/// A degree d schedule has d queries and d + 1 rotations in either direction.
	///
	/// # Errors
	/// Stops at the first visitor error.
	pub fn visit_steps<E>(
		&self,
		adjoint: bool,
		visitor: impl FnMut(TransformStep) -> std::result::Result<(), E>,
	) -> std::result::Result<(), E> {
		let mut steps = TransformStep::standard(self.values(), self.readout);
		if adjoint {
			steps
				.rev()
				.map(TransformStep::adjoint)
				.try_for_each(visitor)
		} else {
			steps.try_for_each(visitor)
		}
	}
}
impl crate::canonical::Canonical for TransformSchedule {
	fn encode(&self, sink: &mut impl FnMut(&[u8])) {
		let Self {
			descriptor,
			phases,
			readout,
			conversion_roundoff,
			projector_response_bound,
		} = self;
		descriptor.encode(sink);
		canonical::floats(phases, sink);
		canonical::float(*readout, sink);
		canonical::float(*conversion_roundoff, sink);
		canonical::optional(*projector_response_bound, sink);
	}
}
// The caller's imported Vec remains retained while conversion allocates its
// output. Also reserve a concurrent frozen phase copy and the finished schedule.
fn admit_phase_conversion(
	sequence: &PhaseSequence<WxSymmetric>,
	policy: NumericalPolicy,
) -> Result<()> {
	let input_bytes = sequence.retained_bytes()?;
	let phases = sequence.values().len();
	let bytes = phases
		.checked_mul(size_of::<f64>())
		.and_then(|converted| converted.checked_add(payload_bytes(phases).ok()?))
		.and_then(|n| n.checked_add(input_bytes))
		.and_then(|n| n.checked_add(size_of::<TransformSchedule>()))
		.and_then(|n| n.checked_add(size_of::<quest_qsp::ConvertedProjectorPhases>()))
		.ok_or(Error::Budget("QSVT conversion bytes"))?;
	crate::matching::admit(bytes, policy)
}
