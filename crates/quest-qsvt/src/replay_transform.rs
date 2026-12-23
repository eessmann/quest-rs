//! Owned QSVT schedules over general replayable encodings, without expanded circuits.
use crate::{Complex64, Error, NumericalPolicy, Result, StandardConvention, canonical};
use quest_qsp::{PhaseSequence, WxSymmetric};
use std::ops::{Div, Mul, Neg};

/// One semantic operation interpreted against the separately prepared source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformStep {
	/// Unconditional Hadamard on the response bit.
	Hadamard,
	/// Unconditional Z rotation on the response bit.
	ResponseRotation(f64),
	/// Coherent exp(i angle (2 Pi - I)) under a signed response control.
	Projector {
		left: bool,
		angle: f64,
		response: bool,
	},
	/// The same whole source U or U adjoint, under a signed response control.
	Oracle { adjoint: bool, response: bool },
}
impl TransformStep {
	const fn adjoint(self) -> Self {
		match self {
			Self::Hadamard => Self::Hadamard,
			Self::ResponseRotation(angle) => Self::ResponseRotation(-angle),
			Self::Projector {
				left,
				angle,
				response,
			} => Self::Projector {
				left,
				angle: -angle,
				response,
			},
			Self::Oracle { adjoint, response } => Self::Oracle {
				adjoint: !adjoint,
				response,
			},
		}
	}
}
/// Heap storage of one frozen phase vector: its elements, `Vec` header and `Arc` counts.
fn payload_bytes(capacity: usize) -> Result<usize> {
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
	descriptor: crate::EncodingDescriptor,
	phases: std::sync::Arc<Vec<f64>>,
	readout: f64,
	conversion_roundoff: f64,
	projector_response_bound: Option<f64>,
}
impl TransformSchedule {
	/// Convert Wx phases using the shared convention algorithm, owning no source records.
	/// # Errors
	/// Rejects descriptor, input/conversion/output capacity and response-width budgets.
	pub fn from_phase_sequence(
		descriptor: crate::EncodingDescriptor,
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
		descriptor: crate::EncodingDescriptor,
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
		descriptor: crate::EncodingDescriptor,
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
		descriptor: crate::EncodingDescriptor,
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
		phases
			.len()
			.checked_sub(1)
			.and_then(|degree| degree.checked_mul(4))
			.and_then(|count| count.checked_add(5))
			.ok_or(Error::Budget("QSVT schedule count"))?;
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
	pub const fn descriptor(&self) -> &crate::EncodingDescriptor {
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
			.logical_space::<crate::Right>(self.descriptor.layout.num_qubits, policy)?;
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
		let space = output.logical_space::<crate::Left>(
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
	/// Lazily replay the admitted phase schedule, preserving the visitor's error type.
	///
	/// # Errors
	/// Propagates visitor errors and checked index failures through `E::from`.
	pub fn visit_steps<E: From<Error>>(
		&self,
		adjoint: bool,
		mut visitor: impl FnMut(TransformStep) -> std::result::Result<(), E>,
	) -> std::result::Result<(), E> {
		let count = self
			.degree()
			.checked_mul(4)
			.and_then(|n| n.checked_add(5))
			.ok_or(Error::Budget("QSVT schedule count"))
			.map_err(E::from)?;
		for ordinal in 0..count {
			let index = if adjoint {
				count
					.checked_sub(ordinal)
					.and_then(|n| n.checked_sub(1))
					.ok_or(Error::Budget("QSVT reverse schedule"))
					.map_err(E::from)?
			} else {
				ordinal
			};
			let step = self.step_at(index).map_err(E::from)?;
			visitor(if adjoint { step.adjoint() } else { step })?;
		}
		Ok(())
	}
	fn step_at(&self, index: usize) -> Result<TransformStep> {
		if index == 0 {
			return Ok(TransformStep::Hadamard);
		}
		let degree = self.degree();
		let branch = degree
			.checked_mul(2)
			.and_then(|n| n.checked_add(1))
			.ok_or(Error::Budget("QSVT branch count"))?;
		let relative = index
			.checked_sub(1)
			.ok_or(Error::Budget("QSVT schedule index"))?;
		let branches = branch
			.checked_mul(2)
			.ok_or(Error::Budget("QSVT branches"))?;
		if relative == branches {
			return Ok(TransformStep::ResponseRotation(self.readout));
		}
		if relative
			== branches
				.checked_add(1)
				.ok_or(Error::Budget("QSVT schedule endpoint"))?
		{
			return Ok(TransformStep::Hadamard);
		}
		if relative >= branches {
			return Err(Error::Encoding("QSVT schedule index"));
		}
		let response = relative >= branch;
		let position = if response {
			relative
				.checked_sub(branch)
				.ok_or(Error::Budget("QSVT branch index"))?
		} else {
			relative
		};
		self.branch_step(position, response)
	}
	fn branch_step(&self, position: usize, response: bool) -> Result<TransformStep> {
		let degree = self.degree();
		let phase = |i: usize| -> Result<f64> {
			let value = *self
				.phases
				.get(i)
				.ok_or(Error::Encoding("QSVT phase index"))?;
			Ok(if response { value.neg() } else { value })
		};
		let rounds = degree
			.checked_div(2)
			.and_then(|n| n.checked_mul(4))
			.ok_or(Error::Budget("QSVT round count"))?;
		if position < rounds {
			let k = degree
				.checked_sub(
					position
						.checked_div(4)
						.and_then(|n| n.checked_mul(2))
						.ok_or(Error::Budget("QSVT round index"))?,
				)
				.ok_or(Error::Budget("QSVT phase index"))?;
			Ok(match position % 4 {
				0 => TransformStep::Projector {
					left: false,
					angle: phase(k)?,
					response,
				},
				1 => TransformStep::Oracle {
					adjoint: false,
					response,
				},
				2 => TransformStep::Projector {
					left: true,
					angle: phase(k.checked_sub(1).ok_or(Error::Budget("QSVT phase index"))?)?,
					response,
				},
				_ => TransformStep::Oracle {
					adjoint: true,
					response,
				},
			})
		} else if degree.is_multiple_of(2) {
			Ok(TransformStep::Projector {
				left: false,
				angle: phase(0)?,
				response,
			})
		} else {
			Ok(
				match position
					.checked_sub(rounds)
					.ok_or(Error::Budget("QSVT terminal index"))?
				{
					0 => TransformStep::Projector {
						left: false,
						angle: phase(1)?,
						response,
					},
					1 => TransformStep::Oracle {
						adjoint: false,
						response,
					},
					_ => TransformStep::Projector {
						left: true,
						angle: phase(0)?,
						response,
					},
				},
			)
		}
	}
}
impl crate::Canonical for TransformSchedule {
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
/// Owns an arbitrary replay encoding and its bound compact QSVT phase schedule.
#[derive(Clone, Debug)]
pub struct ReplayTransform<E: crate::ReplayEncoding> {
	encoding: E,
	schedule: TransformSchedule,
	#[cfg(feature = "certification")]
	projector_certificate:
		Option<std::sync::Arc<quest_qsp::certification::CertifiedProjectorPhases>>,
}
impl<E: crate::ReplayEncoding> ReplayTransform<E> {
	/// Convert Wx phases once and bind them to the complete source descriptor.
	/// # Errors
	/// Rejects conversion/source storage, descriptor and response-width failures.
	pub fn new(
		encoding: E,
		sequence: PhaseSequence<WxSymmetric>,
		policy: NumericalPolicy,
	) -> Result<Self> {
		let schedule = TransformSchedule::from_phase_sequence(
			encoding.descriptor()?,
			sequence,
			Self::schedule_policy(&encoding, policy)?,
		)?;
		Ok(Self::bind(encoding, schedule))
	}
	/// What `policy` leaves for a schedule and whatever is live while it is built.
	/// The schedule accounts for its own struct, which lies inside the transform's.
	fn schedule_policy(encoding: &E, policy: NumericalPolicy) -> Result<NumericalPolicy> {
		let max_bytes = encoding
			.retained_bytes()?
			.checked_add(size_of::<Self>())
			.and_then(|n| n.checked_sub(size_of::<TransformSchedule>()))
			.and_then(|n| policy.max_bytes.checked_sub(n))
			.ok_or(Error::Budget("QSVT source bytes"))?;
		Ok(NumericalPolicy { max_bytes })
	}
	const fn bind(encoding: E, schedule: TransformSchedule) -> Self {
		Self {
			encoding,
			schedule,
			#[cfg(feature = "certification")]
			projector_certificate: None,
		}
	}
	/// Bind an independently owned phase schedule to its exact source contract.
	/// # Errors
	/// Rejects source, layout, construction, normalization or projector mismatches and storage budgets.
	pub fn from_schedule(
		encoding: E,
		schedule: TransformSchedule,
		policy: NumericalPolicy,
	) -> Result<Self> {
		let descriptor = encoding.descriptor()?;
		descriptor.validate()?;
		if descriptor != schedule.descriptor {
			return Err(Error::Encoding("QSVT source/layout/construction mismatch"));
		}
		let result = Self::bind(encoding, schedule);
		crate::matching::admit(result.retained_bytes()?, policy)?;
		Ok(result)
	}
	/// Retain exact independently certified rounded phases and readout.
	/// The schedule factory's one admission equals the finished [`Self::retained_bytes`].
	/// # Errors
	/// Rejects descriptor and source/schedule/certificate storage budgets.
	#[cfg(feature = "certification")]
	pub fn from_certified_projector(
		encoding: E,
		certificate: quest_qsp::certification::CertifiedProjectorPhases,
		policy: NumericalPolicy,
	) -> Result<Self> {
		let schedule = TransformSchedule::from_certified_projector(
			encoding.descriptor()?,
			&certificate,
			Self::schedule_policy(&encoding, policy)?,
		)?;
		let mut result = Self::bind(encoding, schedule);
		result.projector_certificate = Some(std::sync::Arc::new(certificate));
		Ok(result)
	}
	#[cfg(feature = "certification")]
	#[must_use]
	pub fn projector_certificate(
		&self,
	) -> Option<&quest_qsp::certification::CertifiedProjectorPhases> {
		self.projector_certificate.as_deref()
	}
	#[must_use]
	pub const fn encoding(&self) -> &E {
		&self.encoding
	}
	/// The phase schedule, which answers for degree, width, descriptor and steps.
	#[must_use]
	pub const fn schedule(&self) -> &TransformSchedule {
		&self.schedule
	}
	/// Source, phase and certificate storage, with this transform's own struct.
	/// # Errors
	/// Rejects integer overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		let owned = payload_bytes(self.schedule.phases.capacity())?
			.checked_add(self.encoding.retained_bytes()?)
			.and_then(|n| n.checked_add(size_of::<Self>()));
		#[cfg(feature = "certification")]
		let owned = match &self.projector_certificate {
			Some(certificate) => {
				let kept = certificate.retained_bytes()?;
				owned.and_then(|n| n.checked_add(kept))
			}
			None => owned,
		};
		owned.ok_or(Error::Budget("QSVT owned transform bytes"))
	}
	/// Lower steps lazily to whole-unitary primitives; compact projectors remain bit cubes.
	/// # Errors
	/// Propagates source/visitor and checked control failures.
	pub fn visit_gates(
		&self,
		adjoint: bool,
		mut visitor: impl FnMut(crate::ReplayGate) -> Result<()>,
	) -> Result<()> {
		let descriptor = self.schedule.descriptor();
		let width = descriptor.layout.num_qubits;
		let response_mask = crate::matching::bit(width)?;
		self.schedule.visit_steps(adjoint, |step| {
			match step {
				TransformStep::Hadamard => visitor(crate::ReplayGate {
					kind: crate::ReplayKind::H,
					target: Some(width),
					control_mask: 0,
					control_value: 0,
				})?,
				TransformStep::ResponseRotation(angle) => {
					visitor(crate::ReplayGate {
						kind: crate::ReplayKind::Phase(angle.mul(-0.5)),
						target: None,
						control_mask: 0,
						control_value: 0,
					})?;
					visitor(crate::ReplayGate {
						kind: crate::ReplayKind::Phase(angle),
						target: None,
						control_mask: response_mask,
						control_value: response_mask,
					})?;
				}
				TransformStep::Projector {
					left,
					angle,
					response,
				} => {
					let value = if response { response_mask } else { 0 };
					visitor(crate::ReplayGate {
						kind: crate::ReplayKind::Phase(angle.neg()),
						target: None,
						control_mask: response_mask,
						control_value: value,
					})?;
					let projector = if left {
						&descriptor.left
					} else {
						&descriptor.right
					};
					projector.visit_cubes(width, |mask, fixed| {
						// Two equal phases preserve every finite input angle without
						// overflowing an intermediate doubled binary64 parameter.
						let gate = crate::ReplayGate {
							kind: crate::ReplayKind::Phase(angle),
							target: None,
							control_mask: mask | response_mask,
							control_value: fixed | value,
						};
						visitor(gate)?;
						visitor(gate)
					})?;
				}
				TransformStep::Oracle { adjoint, response } => {
					self.encoding.visit_replay(adjoint, &mut |mut gate| {
						gate.control_mask |= response_mask;
						if response {
							gate.control_value |= response_mask;
						}
						visitor(gate)
					})?;
				}
			}
			Ok(())
		})
	}
	/// Replay on remapped complete source/response operands under signed outer controls.
	/// # Errors
	/// Rejects operand/control overlap and propagates visitor failures.
	pub fn visit_mapped_gates(
		&self,
		targets: &[usize],
		outer_mask: usize,
		outer_value: usize,
		adjoint: bool,
		mut visitor: impl FnMut(crate::ReplayGate) -> Result<()>,
	) -> Result<()> {
		crate::owned_replay::validate_mapping(
			self.schedule.num_qubits()?,
			targets,
			outer_mask,
			outer_value,
		)?;
		self.visit_gates(adjoint, |gate| {
			visitor(gate.mapped(targets, outer_mask, outer_value)?)
		})
	}
	/// Small-instance whole-register reference, including failure and padded sectors.
	///
	/// It walks the schedule's steps over the encoding's own reference oracle and
	/// never lowers to gates, so it checks [`Self::visit_gates`] independently.
	/// Admission allows each oracle step one scratch copy of the half it acts on.
	/// # Errors
	/// Rejects full-state shape, nonfinite values and storage admission failures
	/// before mutation, and propagates encoding reference failures.
	pub fn apply_reference(
		&self,
		state: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		let descriptor = self.schedule.descriptor();
		let width = descriptor.layout.num_qubits;
		let half = crate::matching::bit(width)?;
		let live = half
			.checked_mul(size_of::<Complex64>())
			.and_then(|scratch| scratch.checked_add(self.retained_bytes().ok()?))
			.ok_or(Error::Budget("QSVT reference bytes"))?;
		crate::owned_replay::admit_state(state, self.schedule.num_qubits()?, live, policy)?;
		self.schedule.visit_steps(adjoint, |step| {
			let (low, high) = state.split_at_mut(half);
			match step {
				TransformStep::Hadamard => crate::owned_replay::hadamard(state, half),
				TransformStep::ResponseRotation(angle) => {
					for (block, angle) in [(low, angle.mul(-0.5)), (high, angle.mul(0.5))] {
						let phase = Complex64::from_polar(1.0, angle);
						for z in block {
							*z = z.mul(phase);
						}
					}
				}
				TransformStep::Projector {
					left,
					angle,
					response,
				} => {
					let projector = if left {
						&descriptor.left
					} else {
						&descriptor.right
					};
					let space = projector.logical_space::<crate::Left>(width, policy)?;
					let inside = Complex64::from_polar(1.0, angle);
					let outside = inside.conj();
					let block = if response { high } else { low };
					for (coordinate, z) in block.iter_mut().enumerate() {
						*z = z.mul(if space.contains_coordinate(coordinate) == Some(true) {
							inside
						} else {
							outside
						});
					}
				}
				TransformStep::Oracle { adjoint, response } => {
					let block = if response { high } else { low };
					self.encoding.apply_reference(block, adjoint, policy)?;
				}
			}
			Ok::<(), Error>(())
		})?;
		crate::owned_replay::require_finite(state)
	}
	/// Small-instance reference preserving controls, remapped operands and spectators.
	/// It replays [`Self::visit_mapped_gates`], so it does not check the gate lowering.
	/// # Errors
	/// Rejects malformed mappings, nonfinite states and full-state storage budgets.
	pub fn apply_mapped_reference(
		&self,
		state: &mut [Complex64],
		targets: &[usize],
		outer_mask: usize,
		outer_value: usize,
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		if state.is_empty() || !state.len().is_power_of_two() {
			return Err(Error::Encoding("owned replay state shape"));
		}
		let width = usize::try_from(state.len().ilog2())
			.map_err(|_| Error::Budget("owned replay width"))?;
		crate::owned_replay::admit_state(state, width, self.retained_bytes()?, policy)?;
		crate::owned_replay::validate_mapping(
			self.schedule.num_qubits()?,
			targets,
			outer_mask,
			outer_value,
		)?;
		if outer_mask >= state.len() || targets.iter().any(|&t| t >= width) {
			return Err(Error::Encoding("owned replay physical width"));
		}
		self.visit_mapped_gates(targets, outer_mask, outer_value, adjoint, |gate| {
			crate::owned_replay::apply_gate(state, gate)
		})?;
		crate::owned_replay::require_finite(state)
	}
	/// Expand bounded conventional instructions without a dense unitary snapshot.
	/// # Errors
	/// Rejects gate/storage count overflow and circuit admission failures.
	pub fn to_oracle(&self, policy: NumericalPolicy) -> Result<crate::OracleFragment> {
		let mut count = 0usize;
		self.visit_gates(false, |_| {
			count = count
				.checked_add(1)
				.ok_or(Error::Budget("QSVT replay gate count"))?;
			Ok(())
		})?;
		crate::replay::oracle_from_replay(
			self.schedule.num_qubits()?,
			count,
			self.retained_bytes()?,
			policy,
			|visitor| self.visit_gates(false, visitor),
		)
	}
}
