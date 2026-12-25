//! Matching target layout, outer-control admission and color Hadamard staging.
use super::shape::MatchingShape;
use crate::qsvt::{
	Result,
	source_transform::{Controls, ExecutionEnvelope, part::Admission},
};
use crate::{
	QubitCount, Register, RegisterDeployment, StateVector, environment::RuntimeResources,
	error::BackendResult, preparation::Measured, values::reserve_vec,
};
use quest_qsvt::matching::MatchingHeader;
use quest_qsvt::replay::EncodingDescriptor;
use std::ops::Range;

/// One matching unitary's place on a register, on either context.
pub(in crate::qsvt) struct MatchingLayout<'env> {
	pub(super) count: QubitCount,
	pub(super) targets: Measured<'env, Vec<usize>>,
	header: MatchingHeader,
	pub(super) descriptor: EncodingDescriptor,
	active_mask: usize,
}
/// Everything a matching apply needs that depends on the call.
pub struct MatchingAdmission<'env> {
	pub(super) adjoint: bool,
	pub(super) controls: Controls,
	/// The outer controls' positions, then their outcomes.
	wires: Measured<'env, Vec<i32>>,
}
impl MatchingAdmission<'_> {
	fn wires(&self) -> (&[i32], &[i32]) {
		let (positions, outcomes) = self
			.wires
			.split_at(self.wires.len().checked_div(2).unwrap_or(0));
		(positions, outcomes)
	}
}
impl<'env> MatchingLayout<'env> {
	pub(super) fn new(
		resources: &'env RuntimeResources,
		header: MatchingHeader,
		descriptor: EncodingDescriptor,
		count: QubitCount,
		targets: Vec<usize>,
	) -> crate::Result<Self> {
		if targets.len() != descriptor.layout.num_qubits {
			return Err(crate::Error::Value("matching target count"));
		}
		let active_mask = occupy(0, &targets, count, "invalid matching targets")?;
		Ok(Self {
			count,
			targets: Measured::owned(resources, targets)?,
			header,
			descriptor,
			active_mask,
		})
	}
	/// Local admission of one apply on either context, with the envelope of the fixed
	/// 64-pair matching router.
	pub(super) fn admit(
		&self,
		resources: &'env RuntimeResources,
		deployment: RegisterDeployment,
		adjoint: bool,
		controls: Controls,
	) -> Result<Admission<MatchingAdmission<'env>>> {
		if self.header.color_qubits > 0
			&& deployment.is_distributed()
			&& deployment.local_amplitudes() < 2
		{
			return Err(crate::Error::Unsupported(
				"matching color Hadamards require two local amplitudes",
			)
			.into());
		}
		let mask = controls.mask();
		if mask >= self.count.dimension() || mask & self.active_mask != 0 {
			return Err(crate::Error::Value("invalid matching outer controls").into());
		}
		let envelope = MatchingShape {
			width: self.count.get(),
			ranks: deployment.nodes(),
			flag: self.flag()?,
			color_qubits: self.header.color_qubits,
			records: self.header.record_count,
		}
		.admit()?;
		let length = usize::try_from(mask.count_ones())
			.ok()
			.and_then(|n| n.checked_mul(2))
			.ok_or(crate::Error::Overflow)?;
		let bytes = length
			.checked_mul(size_of::<i32>())
			.ok_or(crate::Error::Overflow)?;
		let wires = Measured::new(resources, bytes, || -> crate::Result<_> {
			let positions =
				|| (0..self.count.get()).filter(|&position| mask & (1 << position) != 0);
			let mut wires = reserve_vec(length)?;
			for position in positions() {
				wires.push(i32::try_from(position).map_err(|_| crate::Error::Overflow)?);
			}
			wires.extend(positions().map(|p| i32::from(controls.value() & (1 << p) != 0)));
			Ok(wires)
		})?;
		Ok(Admission {
			envelope: ExecutionEnvelope {
				live_peak_bytes: resources.allocated_bytes(),
				..envelope
			},
			admitted: MatchingAdmission {
				adjoint,
				controls,
				wires,
			},
		})
	}
	pub(super) fn flag(&self) -> crate::Result<usize> {
		bit(*self
			.targets
			.first()
			.ok_or(crate::Error::Value("missing matching flag"))?)
	}
	pub(super) const fn system_range(&self) -> Range<usize> {
		1..self.header.system_qubits.saturating_add(1)
	}
	pub(super) fn color_range(&self) -> Range<usize> {
		self.header.system_qubits.saturating_add(1)..self.targets.len()
	}
	pub(super) fn extract(&self, basis: usize, range: Range<usize>) -> crate::Result<usize> {
		let mut packed = 0;
		for (local, target_index) in range.enumerate() {
			let target = *self
				.targets
				.get(target_index)
				.ok_or(crate::Error::Value("matching layout index"))?;
			if basis & bit(target)? != 0 {
				packed |= bit(local)?;
			}
		}
		Ok(packed)
	}
	pub(super) fn replace_system(&self, basis: usize, system: usize) -> crate::Result<usize> {
		let mut result = basis;
		for (local, target_index) in self.system_range().enumerate() {
			let mask = bit(*self
				.targets
				.get(target_index)
				.ok_or(crate::Error::Value("matching layout index"))?)?;
			result &= !mask;
			if system & bit(local)? != 0 {
				result |= mask;
			}
		}
		Ok(result)
	}
	pub(super) fn hadamards(
		&self,
		register: &mut Register<'_, StateVector>,
		admitted: &MatchingAdmission<'_>,
	) -> crate::Result<()> {
		let (positions, outcomes) = admitted.wires();
		for index in self.color_range() {
			let target = i32::try_from(
				*self
					.targets
					.get(index)
					.ok_or(crate::Error::Value("matching color target"))?,
			)
			.map_err(|_| crate::Error::Overflow)?;
			if positions.is_empty() {
				quest_sys::apply_hadamard(register.pin(), target)
			} else {
				quest_sys::apply_multi_state_controlled_hadamard(
					register.pin(),
					positions,
					outcomes,
					target,
				)
			}
			.context("applying matching color preparation")?;
		}
		Ok(())
	}
}
/// The mask of `taken` and `targets` together, on a register of `count` qubits.
/// Rejects a target that is outside the register, repeated or already taken.
pub(in crate::qsvt) fn occupy(
	taken: usize,
	targets: &[usize],
	count: QubitCount,
	rejection: &'static str,
) -> crate::Result<usize> {
	targets.iter().try_fold(taken, |mask, &target| {
		if target >= count.get() || mask & bit(target)? != 0 {
			return Err(crate::Error::Value(rejection));
		}
		Ok(mask | bit(target)?)
	})
}
pub(in crate::qsvt) fn bit(position: usize) -> crate::Result<usize> {
	1usize
		.checked_shl(u32::try_from(position).map_err(|_| crate::Error::Overflow)?)
		.ok_or(crate::Error::Overflow)
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub(in crate::qsvt) fn read_local(
	register: &Register<'_, StateVector>,
	index: usize,
) -> crate::Result<quest_qsvt::Complex64> {
	let mut value = [quest_sys::QuestComplex { re: 0.0, im: 0.0 }];
	quest_sys::read_local_qureg_amps(
		&register.native,
		i64::try_from(index).map_err(|_| crate::Error::Overflow)?,
		&mut value,
	)
	.context("reading matching local amplitude")?;
	Ok(quest_qsvt::Complex64::new(value[0].re, value[0].im))
}
