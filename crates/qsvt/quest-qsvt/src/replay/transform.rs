//! Owned replay transform binding an encoding to a compact QSVT phase schedule.
use super::schedule::{TransformSchedule, TransformStep, payload_bytes};
use crate::{Complex64, Error, NumericalPolicy, Result};
use quest_qsp::{PhaseSequence, WxSymmetric};
use std::ops::{Mul, Neg};

/// Owns an arbitrary replay encoding and its bound compact QSVT phase schedule.
#[derive(Clone, Debug)]
pub struct ReplayTransform<E: crate::replay::ReplayEncoding> {
	encoding: E,
	schedule: TransformSchedule,
	#[cfg(feature = "certification")]
	projector_certificate:
		Option<std::sync::Arc<quest_qsp::certification::CertifiedProjectorPhases>>,
}
impl<E: crate::replay::ReplayEncoding> ReplayTransform<E> {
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
		mut visitor: impl FnMut(crate::replay::ReplayGate) -> Result<()>,
	) -> Result<()> {
		let descriptor = self.schedule.descriptor();
		let width = descriptor.layout.num_qubits;
		let response_mask = crate::matching::bit(width)?;
		self.schedule.visit_steps(adjoint, |step| {
			match step {
				TransformStep::Hadamard => visitor(crate::replay::ReplayGate {
					kind: crate::replay::ReplayKind::H,
					target: Some(width),
					control_mask: 0,
					control_value: 0,
				})?,
				TransformStep::ResponseRotation(angle) => {
					visitor(crate::replay::ReplayGate {
						kind: crate::replay::ReplayKind::Phase(angle.mul(-0.5)),
						target: None,
						control_mask: 0,
						control_value: 0,
					})?;
					visitor(crate::replay::ReplayGate {
						kind: crate::replay::ReplayKind::Phase(angle),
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
					visitor(crate::replay::ReplayGate {
						kind: crate::replay::ReplayKind::Phase(angle.neg()),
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
						let gate = crate::replay::ReplayGate {
							kind: crate::replay::ReplayKind::Phase(angle),
							target: None,
							control_mask: mask | response_mask,
							control_value: fixed | value,
						};
						visitor(gate)?;
						visitor(gate)
					})?;
				}
				// Flip the response inside the projector, rotate it, and flip it back.
				TransformStep::SignedProjector { left, angle } => {
					let projector = if left {
						&descriptor.left
					} else {
						&descriptor.right
					};
					let phase = |angle, mask| crate::replay::ReplayGate {
						kind: crate::replay::ReplayKind::Phase(angle),
						target: None,
						control_mask: mask,
						control_value: mask,
					};
					for last in [false, true] {
						projector.visit_cubes(width, |mask, fixed| {
							visitor(crate::replay::ReplayGate {
								kind: crate::replay::ReplayKind::X,
								target: Some(width),
								control_mask: mask,
								control_value: fixed,
							})
						})?;
						if !last {
							visitor(phase(-angle, 0))?;
							visitor(phase(angle, response_mask))?;
							visitor(phase(angle, response_mask))?;
						}
					}
				}
				TransformStep::Query { adjoint } => {
					self.encoding.visit_replay(adjoint, &mut visitor)?;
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
		mut visitor: impl FnMut(crate::replay::ReplayGate) -> Result<()>,
	) -> Result<()> {
		crate::replay::validate_mapping(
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
		crate::replay::admit_state(state, self.schedule.num_qubits()?, live, policy)?;
		self.schedule.visit_steps(adjoint, |step| {
			let (low, high) = state.split_at_mut(half);
			match step {
				TransformStep::Hadamard => crate::replay::hadamard(state, half),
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
					let space = projector.logical_space::<crate::encoding::Left>(width, policy)?;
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
				TransformStep::SignedProjector { left, angle } => {
					let projector = if left {
						&descriptor.left
					} else {
						&descriptor.right
					};
					let space = projector.logical_space::<crate::encoding::Left>(width, policy)?;
					let inside = Complex64::from_polar(1.0, angle);
					for (coordinate, (zero, one)) in low.iter_mut().zip(high).enumerate() {
						let factor = if space.contains_coordinate(coordinate) == Some(true) {
							inside
						} else {
							inside.conj()
						};
						*zero = zero.mul(factor);
						*one = one.mul(factor.conj());
					}
				}
				TransformStep::Query { adjoint } => {
					self.encoding.apply_reference(low, adjoint, policy)?;
					self.encoding.apply_reference(high, adjoint, policy)?;
				}
				TransformStep::Oracle { adjoint, response } => {
					let block = if response { high } else { low };
					self.encoding.apply_reference(block, adjoint, policy)?;
				}
			}
			Ok::<(), Error>(())
		})?;
		crate::replay::require_finite(state)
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
		crate::replay::admit_state(state, width, self.retained_bytes()?, policy)?;
		crate::replay::validate_mapping(
			self.schedule.num_qubits()?,
			targets,
			outer_mask,
			outer_value,
		)?;
		if outer_mask >= state.len() || targets.iter().any(|&t| t >= width) {
			return Err(Error::Encoding("owned replay physical width"));
		}
		self.visit_mapped_gates(targets, outer_mask, outer_value, adjoint, |gate| {
			crate::replay::apply_gate(state, gate)
		})?;
		crate::replay::require_finite(state)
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
