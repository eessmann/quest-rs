//! A transform's register layout: its response qubit and compact projectors.
use super::{Controls, ExecutionEnvelope};
use crate::{
	Error, QubitCount, Register, RegisterDeployment, StateVector,
	environment::RuntimeResources,
	error::BackendResult,
	preparation::{Measured, Retained},
	qsvt::matching::{bit, occupy},
};
use quest_qsvt::replay::{
	CompactProjector, EncodingDescriptor, ReplayGate, ReplayKind, TransformStep,
};
/// Amplitudes one projector pass holds on the stack at a time.
const CHUNK: usize = 256;

struct Projector {
	mask: usize,
	value: usize,
	range: std::ops::Range<usize>,
	/// Each free logical bit's physical bit, with its bit in the packed logical index.
	packed: Vec<(usize, usize)>,
}
impl Projector {
	fn new(p: &CompactProjector, targets: &[usize]) -> crate::Result<Self> {
		let mut mask = 0;
		let mut value = 0;
		let mut packed = crate::values::reserve_vec(targets.len())?;
		for (logical, &physical) in targets.iter().enumerate() {
			let l = bit(logical)?;
			let b = bit(physical)?;
			if p.fixed_mask & l != 0 {
				mask |= b;
				if p.fixed_value & l != 0 {
					value |= b;
				}
			} else {
				packed.push((b, bit(packed.len())?));
			}
		}
		Ok(Self {
			mask,
			value,
			range: p.logical_range.clone(),
			packed,
		})
	}
	fn contains(&self, basis: usize) -> bool {
		basis & self.mask == self.value
			&& self
				.range
				.contains(&self.packed.iter().fold(0, |index, &(physical, logical)| {
					if basis & physical == 0 {
						index
					} else {
						index | logical
					}
				}))
	}
}
pub struct TransformLayout {
	count: QubitCount,
	response: usize,
	response_mask: usize,
	/// The response and every source qubit.
	active: usize,
	left: Projector,
	right: Projector,
}
impl Retained for TransformLayout {
	fn retained_bytes(&self) -> crate::Result<usize> {
		self.left
			.packed
			.retained_bytes()?
			.checked_add(self.right.packed.retained_bytes()?)
			.ok_or(Error::Overflow)
	}
}
impl TransformLayout {
	/// The layout as one measured entry: both projector vectors, charged at their
	/// widest before they are allocated.
	pub fn admit<'env>(
		resources: &'env RuntimeResources,
		descriptor: &EncodingDescriptor,
		count: QubitCount,
		targets: &[usize],
		response: usize,
	) -> crate::Result<Measured<'env, Self>> {
		let upper = targets
			.len()
			.checked_mul(size_of::<[(usize, usize); 2]>())
			.ok_or(Error::Overflow)?;
		Measured::new(resources, upper, || {
			Self::new(descriptor, count, targets, response)
		})
	}
	fn new(
		descriptor: &EncodingDescriptor,
		count: QubitCount,
		targets: &[usize],
		response: usize,
	) -> crate::Result<Self> {
		if targets.len() != descriptor.layout.num_qubits || response >= count.get() {
			return Err(Error::Value("transform response/source width"));
		}
		let active = occupy(
			bit(response)?,
			targets,
			count,
			"transform response/target overlap",
		)?;
		Ok(Self {
			count,
			response,
			response_mask: bit(response)?,
			active,
			left: Projector::new(&descriptor.left, targets)?,
			right: Projector::new(&descriptor.right, targets)?,
		})
	}
	/// Outer controls must lie on spectator qubits of the register.
	pub const fn admit_controls(&self, controls: Controls) -> crate::Result<()> {
		if controls.mask() >= self.count.dimension() || controls.mask() & self.active != 0 {
			return Err(Error::Value("transform outer controls"));
		}
		Ok(())
	}
	/// The controls of a step in one response branch.
	pub const fn branch(&self, response: bool, outer: Controls) -> Controls {
		outer.also(self.response_mask, response)
	}
	pub fn response_gates<E>(
		&self,
		step: TransformStep,
		controls: Controls,
		mut visit: impl FnMut(ReplayGate) -> Result<(), E>,
	) -> Result<(), E> {
		let gate = |kind, target, controls: Controls| ReplayGate {
			kind,
			target,
			control_mask: controls.mask(),
			control_value: controls.value(),
		};
		match step {
			TransformStep::Hadamard => visit(gate(ReplayKind::H, Some(self.response), controls)),
			TransformStep::ResponseRotation(angle) => {
				visit(gate(ReplayKind::Phase(-0.5 * angle), None, controls))?;
				visit(gate(
					ReplayKind::Phase(angle),
					None,
					self.branch(true, controls),
				))
			}
			_ => Ok(()),
		}
	}
	#[allow(
		clippy::arithmetic_side_effects,
		reason = "Finite unit-modulus phase factors update checked bounded native chunks"
	)]
	pub fn phase(
		&self,
		register: &mut Register<'_, StateVector>,
		left: bool,
		angle: f64,
		controls: Controls,
		signed: bool,
	) -> crate::Result<()> {
		// PROTOTYPE: drop the sign, to show that the comparison can fail.
		let signed = signed && std::env::var_os("PROTO_UNSIGNED").is_none();
		let projector = if left { &self.left } else { &self.right };
		let positive = crate::Complex64::from_polar(1., angle);
		let negative = positive.conj();
		let local = register.deployment().local_amplitudes();
		let base = register
			.deployment()
			.rank()
			.checked_mul(local)
			.ok_or(Error::Overflow)?;
		let mut buffer = [quest_sys::QuestComplex { re: 0., im: 0. }; CHUNK];
		for start in (0..local).step_by(CHUNK) {
			let len = local.checked_sub(start).ok_or(Error::Overflow)?.min(CHUNK);
			let first = base.checked_add(start).ok_or(Error::Overflow)?;
			let chunk = buffer.get_mut(..len).ok_or(Error::Overflow)?;
			let start = i64::try_from(start).map_err(|_| Error::Overflow)?;
			quest_sys::read_local_qureg_amps(&register.native, start, chunk)
				.context("reading transform projector")?;
			for (offset, z) in chunk.iter_mut().enumerate() {
				let basis = first.checked_add(offset).ok_or(Error::Overflow)?;
				if basis & controls.mask() != controls.value() {
					continue;
				}
				let flip = signed && basis & self.response_mask != 0;
				let factor = if projector.contains(basis) != flip {
					positive
				} else {
					negative
				};
				let out = crate::Complex64::new(z.re, z.im) * factor;
				*z = quest_sys::QuestComplex {
					re: out.re,
					im: out.im,
				};
			}
			quest_sys::write_local_qureg_amps(register.pin(), start, chunk)
				.context("writing transform projector")?;
		}
		Ok(())
	}
	/// One projector phase: a full local pass in chunks, each read and written once.
	pub fn phase_envelope(&self, deployment: RegisterDeployment) -> Option<ExecutionEnvelope> {
		let local = deployment.local_amplitudes();
		let work = local.checked_mul(self.count.get().checked_add(1)?.checked_mul(64)?)?;
		let calls = local.div_ceil(CHUNK).checked_mul(2)?;
		ExecutionEnvelope::on_every_rank(work, calls, deployment.nodes())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;

	#[gtest]
	fn compact_projectors_preserve_offset_fixed_value_and_logical_bit_order()
	-> googletest::Result<()> {
		let d = EncodingDescriptor {
			rows: 2,
			cols: 2,
			normalization: 1.,
			layout: quest_qsvt::replay::EncodingLayout {
				num_qubits: 3,
				system_mask: 3,
				workspace_mask: 4,
				clean_workspace_mask: 4,
				clean_workspace_value: 4,
			},
			left: CompactProjector {
				fixed_mask: 4,
				fixed_value: 4,
				logical_range: 1..3,
			},
			right: CompactProjector {
				fixed_mask: 5,
				fixed_value: 5,
				logical_range: 0..2,
			},
			errors: quest_qsvt::replay::EncodingErrors {
				preparation: None,
				encoding: None,
				binary64_parameters: true,
			},
			source_identity: 1,
			construction_identity: 2,
		};
		let layout = TransformLayout::new(&d, QubitCount::new(6)?, &[3, 0, 2], 4)?;
		expect_that!(
			layout.retained_bytes()?,
			ge(size_of::<[(usize, usize); 3]>())
		);
		for basis in 0..64 {
			let logical = ((basis >> 3) & 1) | ((basis & 1) << 1) | (((basis >> 2) & 1) << 2);
			expect_eq!(
				layout.left.contains(basis),
				logical & 4 == 4 && (1..3).contains(&(logical & 3)),
				"basis {basis}"
			);
			expect_eq!(
				layout.right.contains(basis),
				logical & 5 == 5,
				"basis {basis}"
			);
		}
		expect_true!(layout.admit_controls(Controls::new(1 << 5, 0)?).is_ok());
		expect_true!(layout.admit_controls(Controls::new(1 << 3, 0)?).is_err());
		Ok(())
	}
}
