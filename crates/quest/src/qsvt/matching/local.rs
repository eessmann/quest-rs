//! Single-process CPU matching unitary preparation and execution.
use super::layout::{MatchingAdmission, MatchingLayout};
use super::local_batch;
use crate::qsvt::{
	Result,
	source_transform::{
		Controls, ExecutionLimits, PreparedSource, RoutingStatistics, RoutingTelemetry,
		part::{Admission, Part, PartRegister},
	},
};
use crate::{
	Environment, QubitCount, Register, RegisterDeployment, StateVector,
	collective::{Effect, ExecutionContext, Operation, Sequence},
	error::BackendResult,
	preparation::{Measured, RegisterShape, RunToken, Stamp},
};
use quest_qsvt::matching::MatchingShard;
use quest_qsvt::replay::EncodingDescriptor;
use std::collections::BTreeSet;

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
