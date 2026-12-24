//! Prepared whole matching unitaries on arbitrary flag/color/failure states.
use super::Result;
use super::source_transform::{
	Controls, ExecutionEnvelope, ExecutionLimits, PreparedSource, RoutingStatistics,
	RoutingTelemetry,
	part::{Admission, Part, PartRegister},
};
use crate::{
	Environment, QubitCount, Register, RegisterDeployment, StateVector,
	collective::{Effect, ExecutionContext, Operation, Sequence},
	environment::RuntimeResources,
	error::BackendResult,
	preparation::{Measured, RegisterShape, Retained, RunToken, Stamp},
	values::reserve_vec,
};
use quest_qsvt::matching::{MatchingHeader, MatchingShard};
use quest_qsvt::replay::EncodingDescriptor;
use std::{collections::BTreeSet, ops::Range};
#[cfg(all(feature = "mpi", quest_native_mpi))]
mod batched;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod collective;
mod local_batch;
mod shape;
#[cfg(all(feature = "mpi", quest_native_mpi))]
mod staging;
pub use shape::MatchingShape;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod preprocess;

/// An execution context that can apply a matching, and the owner that does it there.
pub trait MatchingContext: ExecutionContext {
	type Matching<'r>: PreparedSource<'r, Context = Self>
	where
		Self: 'r;
}
impl MatchingContext for Environment {
	type Matching<'r> = PreparedMatching<'r>;
}

impl Retained for MatchingShard {
	fn retained_bytes(&self) -> crate::Result<usize> {
		self.storage_bytes().map_err(|_| crate::Error::Overflow)
	}
}

/// One matching unitary's place on a register, on either context.
pub(super) struct MatchingLayout<'env> {
	count: QubitCount,
	targets: Measured<'env, Vec<usize>>,
	header: MatchingHeader,
	descriptor: EncodingDescriptor,
	active_mask: usize,
}
/// Everything a matching apply needs that depends on the call.
pub struct MatchingAdmission<'env> {
	adjoint: bool,
	controls: Controls,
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
pub(super) fn occupy(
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
pub(super) fn bit(position: usize) -> crate::Result<usize> {
	1usize
		.checked_shl(u32::try_from(position).map_err(|_| crate::Error::Overflow)?)
		.ok_or(crate::Error::Overflow)
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub(super) fn read_local(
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
fn validate_single(shard: &MatchingShard) -> crate::Result<()> {
	let mut destinations = BTreeSet::new();
	for record in shard.records() {
		let record = record.column();
		if !destinations.insert((record.color, record.destination)) {
			return Err(crate::Error::Value("matching permutation is not injective"));
		}
		if record.destination != record.source
			&& !shard.records().iter().any(|other| {
				let other = other.column();
				(other.color, other.source) == (record.color, record.destination)
			}) {
			return Err(crate::Error::Value("matching permutation is not closed"));
		}
	}
	Ok(())
}
/// The matching unitary prepared on CPU: a prepared source.
///
/// It owns its sparse shard and one native scratch state. No oracle circuit or dense
/// unitary is stored.
pub struct PreparedMatching<'env> {
	environment: &'env Environment,
	scratch: Register<'env, StateVector>,
	layout: MatchingLayout<'env>,
	shard: Measured<'env, MatchingShard>,
	workspace: Measured<'env, local_batch::Workspace>,
	stamp: Stamp<'env>,
	limits: ExecutionLimits,
	id: Sequence,
}
impl Environment {
	/// Prepare the complete matching unitary, retaining only its owned sparse shard.
	/// Targets are flag, ascending local system bits, ascending local color bits.
	/// `limits` govern this matching's standalone applies; a transform or weighted sum
	/// that owns it checks its own.
	/// # Errors
	/// Rejects distributed/GPU execution, bad layout, non-bijective completion or budgets.
	pub fn prepare_matching(
		&self,
		shard: MatchingShard,
		count: QubitCount,
		targets: Vec<usize>,
		limits: ExecutionLimits,
	) -> Result<PreparedMatching<'_>> {
		self.step(Operation::PrepareMatching, &[], |step| {
			let resources = &self.resources;
			if resources.capabilities().gpu
				|| resources.capabilities().distributed
				|| shard.partition().index() != 0
				|| shard.partition().count() != 1
			{
				return Err(crate::Error::Value(
					"local matching preparation requires a single CPU shard",
				)
				.into());
			}
			let header = shard.header();
			let descriptor = EncodingDescriptor::from_matching_header(header)?;
			let layout = MatchingLayout::new(resources, header, descriptor, count, targets)?;
			validate_single(&shard)?;
			let shard = Measured::owned(resources, shard)?;
			let workspace = Measured::new(
				resources,
				local_batch::Workspace::bytes(),
				local_batch::Workspace::new,
			)?;
			let scratch = Register::<StateVector>::admit_allocation(resources, count)?;
			step.commit(
				(layout, shard, workspace, scratch),
				|(layout, shard, workspace, scratch), effect| {
					Ok(PreparedMatching {
						environment: self,
						scratch: Register::allocate_admitted(scratch, count)?,
						layout,
						shard,
						workspace,
						stamp: Stamp::state_vector(resources, count.get()),
						limits,
						id: effect.sequence(),
					})
				},
			)
		})
	}
}
impl PreparedMatching<'_> {
	#[must_use]
	pub fn shard(&self) -> &MatchingShard {
		&self.shard
	}
}
impl<'env> PreparedSource<'env> for PreparedMatching<'env> {
	fn num_qubits(&self) -> QubitCount {
		self.layout.count
	}
	fn targets(&self) -> &[usize] {
		&self.layout.targets
	}
	fn descriptor(&self) -> &EncodingDescriptor {
		&self.layout.descriptor
	}
	fn retained_bytes(&self) -> Result<usize> {
		Ok([
			self.scratch.accounted_bytes(),
			self.layout.targets.bytes(),
			self.shard.bytes(),
			self.workspace.bytes(),
		]
		.into_iter()
		.try_fold(0_usize, usize::checked_add)
		.ok_or(crate::Error::Overflow)?)
	}
}
impl<'env> Part<'env> for PreparedMatching<'env> {
	type Context = Environment;
	type Admitted = MatchingAdmission<'env>;
	const ADMIT: Operation = Operation::MatchingAdmit;
	const APPLY: Operation = Operation::MatchingApply;

	fn context(&self) -> &'env Environment {
		self.environment
	}
	fn stamp(&self) -> &Stamp<'env> {
		&self.stamp
	}
	fn identity(&self) -> Sequence {
		self.id
	}
	fn limits(&self) -> &ExecutionLimits {
		&self.limits
	}
	fn admit_locally(
		&self,
		deployment: RegisterDeployment,
		adjoint: bool,
		controls: Controls,
	) -> Result<Admission<MatchingAdmission<'env>>> {
		self.layout
			.admit(&self.environment.resources, deployment, adjoint, controls)
	}
	fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, Environment>,
		token: &RunToken<'_>,
		register: &mut PartRegister<'r, 'env, Self>,
		admitted: &MatchingAdmission<'env>,
	) -> Result<RoutingTelemetry>
	where
		Environment: 'r,
	{
		let register = effect.register(register);
		debug_assert!(
			self.stamp.accepts(token) && token.is_for(RegisterShape::of(register)),
			"a matching runs only on the register its run admission admitted"
		);
		self.layout.hadamards(register, admitted)?;
		quest_sys::set_qureg_to_clone(self.scratch.pin(), &register.native)
			.context("staging matching permutation")?;
		self.workspace.scratch().apply(
			&self.layout,
			&self.shard,
			register,
			&mut self.scratch,
			admitted,
		)?;
		quest_sys::set_qureg_to_clone(register.pin(), &self.scratch.native)
			.context("installing matching permutation")?;
		self.layout.hadamards(register, admitted)?;
		Ok(RoutingTelemetry::matching(RoutingStatistics::default()))
	}
}
