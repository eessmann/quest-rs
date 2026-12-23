//! The sealed halves of a prepared owner that composes, and the one collective step
//! around them (ADR-0009).
use super::{Applied, Controls, ExecutionEnvelope, ExecutionLimits, RoutingTelemetry};
use crate::{
	RegisterDeployment,
	collective::{Effect, ExecutionContext, Native, NativeRegister, Operation, Sequence, Step},
	preparation::{RunToken, Stamp},
	qsvt::Result,
};

/// What local admission found: the envelope, and everything the effect needs.
pub struct Admission<A> {
	pub envelope: ExecutionEnvelope,
	pub admitted: A,
}

/// The register a part's context runs on.
pub type PartRegister<'r, 'env, P> = <<P as Part<'env>>::Context as ExecutionContext>::Register<'r>;

/// A prepared owner in two halves, so that a parent can run both inside its own step.
pub trait Part<'env>: Sized {
	type Context: ExecutionContext + 'env;
	/// Everything one apply needs that must not be allocated after the commit point.
	type Admitted;
	const ADMIT: Operation;
	const APPLY: Operation;

	fn context(&self) -> &'env Self::Context;
	fn stamp(&self) -> &Stamp<'env>;
	/// The sequence number of the step that prepared this owner.
	fn identity(&self) -> Sequence;
	/// The limits of this owner's own top-level apply.
	fn limits(&self) -> &ExecutionLimits;
	/// Local admission, for a register the owner tree's run admission accepted. It
	/// never communicates.
	///
	/// # Errors
	/// Invalid controls, an unsupported deployment, overflow or the memory budget.
	fn admit_locally(
		&self,
		deployment: RegisterDeployment,
		adjoint: bool,
		controls: Controls,
	) -> Result<Admission<Self::Admitted>>;
	/// Effect-only apply. It may exchange, but opens no step and allocates nothing.
	///
	/// # Errors
	/// Native failure: a job abort under MPI, and returned on a single process.
	fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, Self::Context>,
		token: &RunToken<'_>,
		register: &mut PartRegister<'r, 'env, Self>,
		admitted: &Self::Admitted,
	) -> Result<RoutingTelemetry>
	where
		Self::Context: 'r;
}

/// The whole admission of one top-level call: common inputs, one run admission for the
/// owner tree, local admission, the owner's own limits, and one agreement on the peak.
pub fn admit_call<'env, 'r, P: Part<'env>>(
	part: &P,
	step: &mut Step<'_, P::Context>,
	register: &PartRegister<'r, 'env, P>,
	adjoint: bool,
	controls: Controls,
) -> Result<(RunToken<'env>, Admission<P::Admitted>)>
where
	P::Context: 'r,
{
	step.require_equal_with(|sink| {
		for word in [
			part.identity().get(),
			register.identity().map_or(0, Sequence::get),
			u64::from(adjoint),
			word(controls.mask()),
			word(controls.value()),
		] {
			sink.write_bytes(&word.to_le_bytes());
		}
	});
	let token = part.stamp().admit_run(register.shape())?;
	let mut admission = part.admit_locally(register.deployment(), adjoint, controls)?;
	// Everything the effect uses is live and charged by now.
	let peak = part.context().resources().allocated_bytes();
	admission.envelope.live_peak_bytes = admission.envelope.live_peak_bytes.max(peak);
	part.limits().admit(admission.envelope)?;
	let node_peak = step.agree_max(peak)?;
	part.context()
		.placement()
		.admit_node_peak(node_peak, step.ranks())?;
	Ok((token, admission))
}

/// A common input's word. `usize` is never wider than 64 bits on a supported target.
pub fn word(value: usize) -> u64 {
	u64::try_from(value).unwrap_or(u64::MAX)
}

/// One step with an empty effect.
pub fn admit<'env, 'r, P: Part<'env>>(
	part: &P,
	register: &PartRegister<'r, 'env, P>,
	adjoint: bool,
	controls: Controls,
) -> Result<ExecutionEnvelope>
where
	P::Context: 'r,
{
	part.context().step(P::ADMIT, &[], |step| {
		let (_, admission) = admit_call(part, step, register, adjoint, controls)?;
		step.commit(admission.envelope, |envelope, _| Ok(envelope))
	})
}

/// One step whose effect is the whole apply.
pub fn apply<'env, 'r, P: Part<'env>>(
	part: &mut P,
	register: &mut PartRegister<'r, 'env, P>,
	adjoint: bool,
	controls: Controls,
) -> Result<Applied>
where
	P::Context: 'r,
{
	part.context().step(P::APPLY, &[], |step| {
		let call = admit_call(part, step, register, adjoint, controls)?;
		step.commit(call, |(token, admission), effect| {
			Ok(Applied {
				envelope: admission.envelope,
				telemetry: part.apply_admitted(effect, &token, register, &admission.admitted)?,
			})
		})
	})
}
