//! One executor for native QSVT transforms, over any prepared source on CPU or MPI.
//!
//! A [`PreparedSourceTransform`] owns a [`PreparedSource`] and a phase schedule bound to
//! it. Every apply is one collective step (on a plain [`Environment`], the
//! single-process one): it admits the whole schedule first, then runs the whole
//! schedule as the step's native effect. So an apply either rejects on every rank with
//! the register unchanged, or completes; under MPI nothing can return an error after
//! the register has changed.
//!
//! The schedule is walked on demand. No matrix, circuit or global state is formed, and
//! every failure amplitude, workspace sector and spectator qubit is preserved.
mod controls;
mod envelope;
mod layout;
pub(super) mod part;
mod telemetry;

pub use controls::Controls;
pub use envelope::{ExecutionEnvelope, ExecutionLimits};
pub use telemetry::{RoutingStatistics, RoutingTelemetry};

use super::{Error, Result, matching::PreparedMatching, replay_native::ReplayGateExecutor};
use crate::{
	Environment, QubitCount, RegisterDeployment,
	collective::{Effect, ExecutionContext, Native, Operation, Sequence},
	environment::RuntimeResources,
	preparation::{Measured, Retained, RunToken, Stamp},
};
use layout::TransformLayout;
use part::{Admission, Part, PartRegister, word};
use quest_qsvt::{
	Canonical, CyclicPartition, EncodingDescriptor, MatchingEncoding, MatchingShard,
	NumericalPolicy,
	replay_transform::{ReplayTransform, TransformSchedule, TransformStep},
};

/// A prepared owner that applies one block encoding's oracle, or its adjoint, for a
/// transform to query or on its own.
///
/// Sealed: a composite trusts its source's execution envelope, so only `quest` makes
/// sources. They are the matching unitary, on CPU
/// ([`PreparedMatching`]) and over MPI, and the weighted sum of matchings
/// ([`PreparedMatchingLcu`](super::matching_lcu::PreparedMatchingLcu)) on either.
pub trait PreparedSource<'env>: Part<'env> {
	/// The width of the registers this source runs on.
	fn num_qubits(&self) -> QubitCount;
	/// The physical qubit of each logical source qubit, in descriptor order.
	fn targets(&self) -> &[usize];
	/// The contract of the prepared unitary, which a schedule must match exactly.
	fn descriptor(&self) -> &EncodingDescriptor;
	/// The ledger's charge for this owner and its parts, native scratch included.
	///
	/// # Errors
	/// Overflow.
	fn retained_bytes(&self) -> Result<usize>;
	/// What a standalone [`Self::apply`] may use: one collective step that changes
	/// nothing.
	///
	/// # Errors
	/// A rejection: a register of another environment or width (`RegisterMismatch`),
	/// controls on an active qubit, a limit this source was prepared with, the memory or
	/// node budget, or calls that differ between ranks.
	fn admit<'r>(
		&self,
		register: &SourceRegister<'r, 'env, Self>,
		adjoint: bool,
		controls: Controls,
	) -> Result<ExecutionEnvelope>
	where
		Self::Context: 'r,
	{
		part::admit(self, register, adjoint, controls)
	}
	/// Apply the whole unitary or its adjoint where the outer controls hold: one
	/// collective step, which admits first.
	///
	/// # Errors
	/// A rejection, as for [`Self::admit`], with the register unchanged. On a single
	/// process also a native failure, which leaves the register unspecified; under MPI
	/// that is a job abort.
	fn apply<'r>(
		&mut self,
		register: &mut SourceRegister<'r, 'env, Self>,
		adjoint: bool,
		controls: Controls,
	) -> Result<Applied>
	where
		Self::Context: 'r,
	{
		part::apply(self, register, adjoint, controls)
	}
}
/// The state-vector register a source runs on: a `Register` or a `CollectiveRegister`.
pub type SourceRegister<'r, 'env, S> = PartRegister<'r, 'env, S>;

/// A completed apply: what it was admitted to use, and what its routing did.
#[derive(Clone, Copy, Debug)]
pub struct Applied {
	pub envelope: ExecutionEnvelope,
	pub telemetry: RoutingTelemetry,
}

/// What a transform may be prepared for, and what one apply of it may use.
///
/// Steps, queries and preparation work follow from the degree, the width and the rank
/// count, so the degree is the only preparation limit besides the memory budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransformLimits {
	pub max_degree: usize,
	pub execution: ExecutionLimits,
}
impl Default for TransformLimits {
	fn default() -> Self {
		Self {
			max_degree: 1_000_000,
			execution: ExecutionLimits::default(),
		}
	}
}

impl Retained for TransformSchedule {
	fn retained_bytes(&self) -> crate::Result<usize> {
		self.retained_bytes().map_err(|_| crate::Error::Overflow)
	}
}

/// A phase schedule bound to the prepared source it queries.
pub struct PreparedSourceTransform<'env, S: PreparedSource<'env>> {
	source: S,
	schedule: Measured<'env, TransformSchedule>,
	layout: Measured<'env, TransformLayout>,
	executor: ReplayGateExecutor<'env, S::Context>,
	stamp: Stamp<'env>,
	limits: ExecutionLimits,
	id: Sequence,
}
/// The local admission of each of the four query patterns the schedule uses.
pub struct TransformAdmission<A> {
	adjoint: bool,
	controls: Controls,
	queries: [Option<Admission<A>>; 4],
}
const fn pattern(adjoint: bool, response: bool) -> usize {
	match (adjoint, response) {
		(false, false) => 0,
		(false, true) => 1,
		(true, false) => 2,
		(true, true) => 3,
	}
}
/// The fixed arithmetic of adding one part's telemetry to its parent's.
pub(super) fn rollup(ranks: usize) -> Result<ExecutionEnvelope> {
	Ok(ExecutionEnvelope::on_every_rank(128, 0, ranks).ok_or(crate::Error::Overflow)?)
}

impl<'env, S: PreparedSource<'env>> PreparedSourceTransform<'env, S> {
	/// Bind `schedule` to `source`, with the response on physical qubit `response`: one
	/// collective step.
	///
	/// A rejection drops the source, after the step has closed.
	///
	/// # Errors
	/// A rejection: a schedule made for another source, a degree above the limit, a
	/// response on a source qubit or outside the register, the memory or node budget, or
	/// a schedule, response, targets or limits that differ between ranks.
	pub fn prepare(
		source: S,
		response: usize,
		schedule: TransformSchedule,
		limits: TransformLimits,
	) -> Result<Self> {
		let context = source.context();
		let resources = context.resources();
		// Held out here: a source may own collective resources, whose drop would open a
		// step during this one's admission.
		let mut consumed = Some(source);
		context.step(Operation::PrepareSourceTransform, &[], |step| {
			let source = consumed.as_ref().ok_or(MISSING_SOURCE)?;
			step.require_equal_with(|sink| {
				for value in [response, source.num_qubits().get(), limits.max_degree] {
					sink.write_bytes(&word(value).to_le_bytes());
				}
				sink.write_bytes(&source.identity().get().to_le_bytes());
				limits.execution.encode(sink);
				for &target in source.targets() {
					sink.write_bytes(&word(target).to_le_bytes());
				}
				schedule.encode(&mut |bytes: &[u8]| sink.write_bytes(bytes));
			});
			if source.descriptor() != schedule.descriptor() {
				return Err(crate::Error::Value("schedule and prepared source differ").into());
			}
			if schedule.degree() > limits.max_degree {
				return Err(crate::Error::Value("transform degree limit").into());
			}
			let count = source.num_qubits();
			let stamp = Stamp::state_vector(resources, count.get());
			stamp.covers(source.stamp())?;
			let layout = TransformLayout::admit(
				resources,
				source.descriptor(),
				count,
				source.targets(),
				response,
			)?;
			let schedule = Measured::owned(resources, schedule)?;
			let executor = ReplayGateExecutor::prepare_locally(context, count)?;
			let node_peak = step.agree_max(resources.allocated_bytes())?;
			context
				.placement()
				.admit_node_peak(node_peak, step.ranks())?;
			step.commit(
				(schedule, layout, executor, stamp),
				|(schedule, layout, executor, stamp), effect| {
					Ok(Self {
						source: consumed.take().ok_or(MISSING_SOURCE)?,
						schedule,
						layout,
						executor,
						stamp,
						limits: limits.execution,
						id: effect.sequence(),
					})
				},
			)
		})
	}
	/// What an [`Self::apply`] may use: one collective step that changes nothing.
	///
	/// # Errors
	/// A rejection: a register of another environment or width (`RegisterMismatch`),
	/// controls on a source or response qubit, a limit this transform was prepared with,
	/// the memory or node budget, or calls that differ between ranks.
	pub fn admit<'r>(
		&self,
		register: &SourceRegister<'r, 'env, S>,
		adjoint: bool,
		controls: Controls,
	) -> Result<ExecutionEnvelope>
	where
		S::Context: 'r,
	{
		part::admit(self, register, adjoint, controls)
	}
	/// Apply the whole transform or its adjoint where the outer controls hold: one
	/// collective step, which admits first.
	///
	/// # Errors
	/// A rejection, as for [`Self::admit`], with the register unchanged. On a single
	/// process also a native failure, which leaves the register unspecified; under MPI
	/// that is a job abort.
	pub fn apply<'r>(
		&mut self,
		register: &mut SourceRegister<'r, 'env, S>,
		adjoint: bool,
		controls: Controls,
	) -> Result<Applied>
	where
		S::Context: 'r,
	{
		part::apply(self, register, adjoint, controls)
	}
	/// The bound schedule. In the standard layout its `input_state` and
	/// `success_amplitudes` address this transform's register directly.
	#[must_use]
	pub fn schedule(&self) -> &TransformSchedule {
		&self.schedule
	}
	#[must_use]
	pub const fn source(&self) -> &S {
		&self.source
	}
	#[must_use]
	pub fn num_qubits(&self) -> QubitCount {
		self.source.num_qubits()
	}
	/// The sequence number of the step that prepared this transform.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
}
const MISSING_SOURCE: Error = Error::Runtime(crate::Error::Value("the prepared source moved"));

impl<'env, S: PreparedSource<'env>> Part<'env> for PreparedSourceTransform<'env, S> {
	type Context = S::Context;
	type Admitted = TransformAdmission<S::Admitted>;
	const ADMIT: Operation = Operation::SourceTransformAdmit;
	const APPLY: Operation = Operation::SourceTransformApply;

	fn context(&self) -> &'env Self::Context {
		self.source.context()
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
	/// Walk the schedule once, admitting each of the at most four query patterns once.
	fn admit_locally(
		&self,
		deployment: RegisterDeployment,
		adjoint: bool,
		controls: Controls,
	) -> Result<Admission<Self::Admitted>> {
		self.layout.admit_controls(controls)?;
		let phase = self
			.layout
			.phase_envelope(deployment)
			.ok_or(crate::Error::Overflow)?;
		let rollup = rollup(deployment.nodes())?;
		let mut queries = [None, None, None, None];
		let mut envelope = ExecutionEnvelope::default();
		self.schedule.visit_steps(adjoint, |step| -> Result<()> {
			match step {
				TransformStep::Oracle { adjoint, response } => {
					let slot = queries
						.get_mut(pattern(adjoint, response))
						.ok_or(crate::Error::Overflow)?;
					let query: &mut Admission<_> = match slot {
						Some(query) => query,
						None => slot.insert(self.source.admit_locally(
							deployment,
							adjoint,
							self.layout.branch(response, controls),
						)?),
					};
					envelope = envelope.then(query.envelope)?.then(rollup)?;
				}
				TransformStep::Projector { .. } => envelope = envelope.then(phase)?,
				TransformStep::Hadamard | TransformStep::ResponseRotation(_) => {
					self.layout
						.response_gates(step, controls, |gate| -> Result<()> {
							envelope =
								envelope.then(self.executor.admit_gate(deployment, gate)?)?;
							Ok(())
						})?;
				}
			}
			Ok(())
		})?;
		Ok(Admission {
			envelope,
			admitted: TransformAdmission {
				adjoint,
				controls,
				queries,
			},
		})
	}
	fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, Self::Context>,
		token: &RunToken<'_>,
		register: &mut PartRegister<'r, 'env, Self>,
		admitted: &Self::Admitted,
	) -> Result<RoutingTelemetry>
	where
		Self::Context: 'r,
	{
		let Self {
			source,
			schedule,
			layout,
			executor,
			..
		} = self;
		let controls = admitted.controls;
		let mut telemetry = RoutingTelemetry::default();
		schedule.visit_steps(admitted.adjoint, |step| -> Result<()> {
			match step {
				TransformStep::Oracle { adjoint, response } => {
					let query = admitted
						.queries
						.get(pattern(adjoint, response))
						.and_then(Option::as_ref)
						.ok_or(crate::Error::Value("a query pattern was not admitted"))?;
					telemetry.query(source.apply_admitted(
						effect,
						token,
						register,
						&query.admitted,
					)?);
				}
				TransformStep::Projector {
					left,
					angle,
					response,
				} => layout.phase(
					effect.register(register),
					left,
					angle,
					layout.branch(response, controls),
				)?,
				TransformStep::Hadamard | TransformStep::ResponseRotation(_) => {
					layout.response_gates(step, controls, |gate| {
						executor.apply_gate(token, effect.register(register), gate)
					})?;
				}
			}
			Ok(())
		})?;
		Ok(telemetry)
	}
}

/// The standard layout: source qubits at `0..w` in descriptor order, on a register of
/// width `w + 1` whose last qubit is the response.
fn standard_layout(descriptor: &EncodingDescriptor) -> Result<(QubitCount, Vec<usize>)> {
	let width = descriptor.layout.num_qubits;
	let count = QubitCount::new(width.checked_add(1).ok_or(crate::Error::Overflow)?)?;
	Ok((count, (0..width).collect()))
}
impl<'env, S: PreparedSource<'env>> PreparedSourceTransform<'env, S> {
	/// Prepare over a source in the standard layout.
	fn standard(source: S, schedule: TransformSchedule, limits: TransformLimits) -> Result<Self> {
		let response = source.targets().len();
		Self::prepare(source, response, schedule, limits)
	}
}
/// What the environment can still hold.
const fn free_budget(resources: &RuntimeResources) -> NumericalPolicy {
	NumericalPolicy {
		max_bytes: resources
			.memory_budget()
			.bytes()
			.saturating_sub(resources.allocated_bytes()),
	}
}
impl Environment {
	/// Prepare a portable matching transform in the standard layout: source qubits at
	/// `0..w` and the response at `w`, on a register of width `w + 1`.
	///
	/// The transform's records are copied, within this environment's free memory budget.
	/// For other layouts, prepare the matching with its targets and call
	/// [`PreparedSourceTransform::prepare`].
	/// # Errors
	/// Rejects a degree above the limit, unsupported deployments and the memory budget.
	pub fn prepare_matching_transform(
		&self,
		transform: &ReplayTransform<MatchingEncoding>,
		limits: TransformLimits,
	) -> Result<PreparedSourceTransform<'_, PreparedMatching<'_>>> {
		let shard = MatchingShard::from_encoding(
			transform.encoding(),
			CyclicPartition::new(0, 1)?,
			free_budget(&self.resources),
		)?;
		let schedule = transform.schedule().clone();
		let (count, targets) = standard_layout(schedule.descriptor())?;
		let source = self.prepare_matching(shard, count, targets, limits.execution)?;
		PreparedSourceTransform::standard(source, schedule, limits)
	}
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
impl<'comm, 'runtime> crate::collective::CollectiveEnvironment<'comm, 'runtime> {
	/// Prepare this rank's matching shard and the common schedule in the standard layout:
	/// source qubits at `0..w` and the response at `w`, on a register of width `w + 1`.
	///
	/// Two collective steps: the matching's preparation, then the transform's, which
	/// rejects a schedule made for another matching.
	/// # Errors
	/// A rejection by either step.
	pub fn prepare_matching_transform(
		&self,
		shard: MatchingShard,
		schedule: TransformSchedule,
		limits: TransformLimits,
	) -> Result<
		PreparedSourceTransform<
			'_,
			super::matching::collective::PreparedMatching<'_, 'comm, 'runtime>,
		>,
	> {
		let source = self.prepare_matching_in(
			shard,
			standard_layout,
			limits.execution,
			self.node_placement(),
		)?;
		PreparedSourceTransform::standard(source, schedule, limits)
	}
}
