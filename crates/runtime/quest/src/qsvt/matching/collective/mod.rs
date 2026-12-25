//! Whole matching unitaries using owned coefficient shards and local native states.
mod admission;
mod scalar;
mod transport;

pub(crate) use admission::preparation_scratch_bytes;
pub(super) use transport::get;
pub(crate) use transport::reduce_coverage;

use super::batched::{BatchExecution, RoutingWorkspace};
use super::{MatchingAdmission, MatchingContext, MatchingLayout, staging::RoutingState};
use crate::qsvt::{
	Result,
	source_transform::{
		Controls, ExecutionLimits, PreparedSource, RoutingTelemetry,
		part::{Admission, Part, PartRegister},
	},
};
use crate::{
	QubitCount, Register, RegisterDeployment, StateVector,
	collective::{
		CollectiveEnvironment, Effect, ExecutionContext, NativeRegister, NodePlacement, Operation,
		Sequence,
	},
	preparation::{Measured, RunToken, Stamp},
};
use admission::{admit_coverage, admit_peak, admit_permutation};
use quest_qsvt::canonical::Canonical;
use quest_qsvt::matching::MatchingShard;
use quest_qsvt::replay::EncodingDescriptor;

/// The matching unitary prepared over MPI: a prepared source.
///
/// This rank owns only its immutable coefficient partition, the matching header, the
/// mapped targets, bounded routing buffers and one local scratch state partition for
/// the permutation's output.
pub struct PreparedMatching<'env, 'comm, 'runtime> {
	pub(super) environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	pub(super) scratch: Register<'env, StateVector>,
	pub(super) shard: Measured<'env, MatchingShard>,
	pub(super) layout: MatchingLayout<'env>,
	routing: Measured<'env, RoutingWorkspace>,
	stamp: Stamp<'env>,
	limits: ExecutionLimits,
	id: Sequence,
}
impl<'comm, 'runtime> MatchingContext for CollectiveEnvironment<'comm, 'runtime> {
	type Matching<'r>
		= PreparedMatching<'r, 'comm, 'runtime>
	where
		Self: 'r;
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Admit scalar identity, local shard ownership and global permutation closure,
	/// then allocate the owned scratch state: one collective step.
	///
	/// No circuit is retained. Scratch owns one additional native state partition.
	/// Simultaneous node storage is bounded by the environment's node placement.
	/// `limits` govern this matching's standalone applies; a transform or weighted sum
	/// that owns it checks its own.
	/// # Errors
	/// Rejects inconsistent headers/layouts/limits, malformed shards, GPU execution or
	/// budgets collectively.
	pub fn prepare_matching(
		&self,
		shard: MatchingShard,
		count: QubitCount,
		targets: Vec<usize>,
		limits: ExecutionLimits,
	) -> Result<PreparedMatching<'_, 'comm, 'runtime>> {
		self.prepare_matching_in(
			shard,
			|_| Ok((count, targets)),
			limits,
			self.node_placement(),
		)
	}
	/// Prepare in the layout made from the shard's descriptor, so that a layout only one
	/// rank fails to make is still a rejection. A caller that enforces a tighter rank cap
	/// passes a placement narrower than the environment's.
	pub(crate) fn prepare_matching_in(
		&self,
		shard: MatchingShard,
		layout: impl FnOnce(&EncodingDescriptor) -> Result<(QubitCount, Vec<usize>)>,
		limits: ExecutionLimits,
		placement: NodePlacement,
	) -> Result<PreparedMatching<'_, 'comm, 'runtime>> {
		let resources = &self.resources;
		self.step(Operation::PrepareMatching, &[], |step| {
			let parts = step.ranks();
			if resources.capabilities().gpu
				|| shard.partition().index() != step.rank()
				|| shard.partition().count() != parts
			{
				return Err(
					crate::Error::Value("matching shard ownership or CPU deployment").into(),
				);
			}
			let header = shard.header();
			let descriptor = EncodingDescriptor::from_matching_header(header)?;
			let (count, targets) = layout(&descriptor)?;
			let layout = MatchingLayout::new(resources, header, descriptor, count, targets)?;
			step.require_equal_with(|sink| {
				header.encode(&mut |bytes: &[u8]| sink.write_bytes(bytes));
				limits.encode(sink);
				sink.write_word(count.get());
				for &target in &*layout.targets {
					sink.write_word(target);
				}
			});
			let shard = Measured::owned(resources, shard)?;
			admit_peak(step, resources, &shard, count, placement)?;
			let mut validation = resources.reserve(
				shard
					.records()
					.len()
					.checked_mul(size_of::<(usize, usize)>())
					.and_then(|n| {
						n.checked_add(quest_qsvt::matching::RECORD_FINGERPRINT_SCRATCH_BYTES)
					})
					.ok_or(crate::Error::Overflow)?,
			)?;
			admit_coverage(step, &shard)?;
			admit_permutation(step, &shard, resources, &mut validation, count, placement)?;
			drop(validation);
			let routing =
				Measured::new(resources, RoutingWorkspace::bytes()?, RoutingWorkspace::new)?;
			let scratch = self.admit_state_vector_local(count, parts)?;
			let peak = step.agree_max(resources.allocated_bytes())?;
			placement.admit_node_peak(peak, parts)?;
			step.commit(
				(shard, layout, routing, scratch),
				|(shard, layout, routing, scratch), effect| {
					Ok(PreparedMatching {
						environment: self,
						scratch: Register::allocate_admitted(scratch, count)?,
						shard,
						layout,
						routing,
						stamp: Stamp::state_vector(resources, count.get()),
						limits,
						id: effect.sequence(),
					})
				},
			)
		})
	}
}
impl<'env> PreparedSource<'env> for PreparedMatching<'env, '_, '_> {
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
			self.routing.bytes(),
		]
		.into_iter()
		.try_fold(0_usize, usize::checked_add)
		.ok_or(crate::Error::Overflow)?)
	}
}
impl<'env, 'comm, 'runtime> Part<'env> for PreparedMatching<'env, 'comm, 'runtime> {
	type Context = CollectiveEnvironment<'comm, 'runtime>;
	type Admitted = MatchingAdmission<'env>;
	const ADMIT: Operation = Operation::MatchingAdmit;
	const APPLY: Operation = Operation::MatchingApply;

	fn context(&self) -> &'env Self::Context {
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
		if self.scratch.deployment().local_amplitudes() != deployment.local_amplitudes() {
			return Err(crate::Error::Value("matching staging partition length").into());
		}
		self.layout
			.admit(&self.environment.resources, deployment, adjoint, controls)
	}
	/// Bounded native-owner batches over indexed native transfers: all packet, state and
	/// coefficient storage remains local or bounded.
	fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, Self::Context>,
		token: &RunToken<'_>,
		register: &mut PartRegister<'r, 'env, Self>,
		admitted: &MatchingAdmission<'env>,
	) -> Result<RoutingTelemetry>
	where
		Self::Context: 'r,
	{
		debug_assert!(
			self.stamp.accepts(token) && token.is_for(register.shape()),
			"a matching runs only on the register its run admission admitted"
		);
		let register = effect.register(register);
		self.layout.hadamards(register, admitted)?;
		let mut execution = BatchExecution {
			layout: &self.layout,
			shard: &self.shard,
			state: RoutingState::stage(register, &mut self.scratch)?,
			admitted,
		};
		let statistics = self
			.routing
			.scratch()
			.apply(&mut effect.lane(), &mut execution)?;
		execution.state.commit()?;
		self.layout.hadamards(register, admitted)?;
		Ok(RoutingTelemetry::matching(statistics))
	}
}
impl PreparedMatching<'_, '_, '_> {
	#[must_use]
	pub fn shard(&self) -> &MatchingShard {
		&self.shard
	}
	/// Native deployment of the independently owned permutation scratch register.
	#[must_use]
	pub const fn scratch_deployment(&self) -> RegisterDeployment {
		self.scratch.deployment()
	}
}
