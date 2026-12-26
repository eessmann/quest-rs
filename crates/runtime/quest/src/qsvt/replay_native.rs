//! Checked primitive gate streams on either execution context.
//!
//! A gate stream is pure and local (ADR-0015): each rank visits the same gates without
//! communicating. So a stream is admitted by one local dry run, which validates every
//! gate before any of them runs, and applied by an effect that opens no step
//! (ADR-0009). [`ReplayGateExecutor::replay`] is one collective step around both halves.
use super::{Result, source_transform::ExecutionEnvelope};
use crate::{
	QubitCount, Register, RegisterDeployment, StateVector,
	collective::{Effect, ExecutionContext, NativeRegister, Operation, Sequence},
	execution::{self, NativeControls},
	native_admission::admit_dense_partition,
	preparation::{Measured, RegisterShape, Retained, ShapeRunToken, Stamp},
};
use quest_compile::{BoundGate, GateAction, dispatch_recipe::GateRecipe};
use quest_qsvt::replay::{ReplayGate, ReplayKind};

const fn action(kind: ReplayKind) -> GateAction {
	match kind {
		ReplayKind::H => GateAction::Gate(BoundGate::H),
		ReplayKind::X => GateAction::Gate(BoundGate::X),
		ReplayKind::Ry(angle) => GateAction::Gate(BoundGate::Ry(angle)),
		ReplayKind::Phase(angle) => GateAction::GlobalPhase(angle),
	}
}

impl Retained for NativeControls {
	fn retained_bytes(&self) -> crate::Result<usize> {
		[
			self.wires.retained_bytes()?,
			self.states.retained_bytes()?,
			self.zeros.retained_bytes()?,
			self.phase_targets.retained_bytes()?,
		]
		.into_iter()
		.try_fold(0_usize, usize::checked_add)
		.ok_or(crate::Error::Overflow)
	}
}

/// What a gate stream passes each of its gates to, stopping at the first error.
pub type GateVisitor<'v> = &'v mut dyn FnMut(ReplayGate) -> quest_qsvt::Result<()>;

/// One gate stream's admission on one register: every gate is valid and fits this
/// rank's partition, and the effect must see as many gates as the dry run did.
#[must_use = "an admitted stream has not run yet"]
pub struct ReplayAdmission<'env> {
	token: ShapeRunToken<'env>,
	gates: usize,
}
impl ReplayAdmission<'_> {
	/// The number of gates the dry run visited.
	#[must_use]
	pub const fn gates(&self) -> usize {
		self.gates
	}
}

/// Prepared control scratch that replays gate streams on state vectors of one width.
///
/// A stream is a pure function that visits the same gates each time it is called: once
/// in admission, and once in the effect. Callers admit its work and provenance.
pub struct ReplayGateExecutor<'env, C: ExecutionContext> {
	environment: &'env C,
	stamp: Stamp<'env>,
	count: QubitCount,
	controls: Measured<'env, NativeControls>,
}
impl<'env, C: ExecutionContext> ReplayGateExecutor<'env, C> {
	/// Charge the control scratch: one collective step.
	/// # Errors
	/// A rejection: insufficient memory on any rank, or widths that differ between ranks.
	pub fn new(environment: &'env C, count: QubitCount) -> Result<Self> {
		environment.step(Operation::ReplayExecutor, &[], |step| {
			step.require_equal_with(|sink| sink.write_word(count.get()));
			let executor = Self::prepare_locally(environment, count)?;
			step.commit(executor, |executor, _| Ok(executor))
		})
	}
	/// [`Self::new`] without its step, for an owner that prepares the executor in its own.
	pub(crate) fn prepare_locally(environment: &'env C, count: QubitCount) -> crate::Result<Self> {
		let resources = environment.resources();
		let width = count.get();
		let bytes = width
			.checked_mul(const { 3 * size_of::<i32>() + size_of::<usize>() })
			.and_then(|n| n.checked_add(size_of::<i32>()))
			.ok_or(crate::Error::Overflow)?;
		Ok(Self {
			environment,
			stamp: Stamp::state_vector(resources, width),
			count,
			controls: Measured::new(resources, bytes, || {
				NativeControls::with_capacity(width, true)
			})?,
		})
	}
	pub(crate) const fn retained_bytes(&self) -> usize {
		self.controls.bytes()
	}
	/// Local admission: dry-run the stream once, validating and counting its gates. It
	/// never communicates, so a caller runs it in its own step's admission.
	/// # Errors
	/// An indeterminate register, a register of another environment or width
	/// (`RegisterMismatch`), GPU deployment, a malformed gate, a dense gate that
	/// this rank's partition cannot hold, or the stream's own error.
	pub fn admit<'r>(
		&self,
		register: &C::Register<'r>,
		stream: impl FnOnce(GateVisitor<'_>) -> quest_qsvt::Result<()>,
	) -> Result<ReplayAdmission<'env>>
	where
		C: 'r,
	{
		register.require_determinate()?;
		let token = self.stamp.admit_run(register.shape())?;
		let deployment = register.deployment();
		let mut gates = 0_usize;
		visit(stream, |gate| {
			self.admit_gate(deployment, gate)?;
			gates = gates.checked_add(1).ok_or(crate::Error::Overflow)?;
			Ok(())
		})?;
		Ok(ReplayAdmission { token, gates })
	}
	/// Effect-only apply of a stream [`Self::admit`] admitted. It opens no step.
	/// Supply the same gates in the same order as during admission. The executor
	/// checks the gate count and each gate's validity. It cannot detect a valid
	/// substitution of the same length.
	/// # Errors
	/// An indeterminate register is refused even with a prior admission. An
	/// incompatible admission, changed gate count, invalid gate, stream error or
	/// native error fails the effect, leaving a single-process register
	/// indeterminate. Under MPI an effect failure aborts the job.
	pub fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, C>,
		register: &mut C::Register<'r>,
		admission: &ReplayAdmission<'_>,
		stream: impl FnOnce(GateVisitor<'_>) -> quest_qsvt::Result<()>,
	) -> Result<()>
	where
		C: 'r,
	{
		self.apply_native(effect.register(register), admission, stream)
	}
	/// [`Self::apply_admitted`] on the register the effect already gave, for a stream that
	/// needs the effect itself.
	pub(crate) fn apply_native(
		&mut self,
		register: &mut Register<'_, StateVector>,
		admission: &ReplayAdmission<'_>,
		stream: impl FnOnce(GateVisitor<'_>) -> quest_qsvt::Result<()>,
	) -> Result<()> {
		const CHANGED: crate::Error = crate::Error::Value("the gate count changed after admission");
		register.run_admitted(|register| {
			self.stamp
				.verify_token(&admission.token, RegisterShape::of(register))?;
			let mut remaining = admission.gates;
			visit(stream, |gate| {
				remaining = remaining.checked_sub(1).ok_or(CHANGED)?;
				self.apply_gate(&admission.token, register, gate)
			})?;
			if remaining != 0 {
				return Err(CHANGED.into());
			}
			Ok(())
		})
	}
	/// Admit a stream, then apply it: one collective step, however many gates it has.
	/// # Errors
	/// A rejection, as for [`Self::admit`], with the register unchanged. On a single
	/// process also an effect failure, as for [`Self::apply_admitted`], which leaves the
	/// register indeterminate. Under MPI an effect failure aborts the job.
	pub fn replay<'r>(
		&mut self,
		register: &mut C::Register<'r>,
		stream: impl Fn(GateVisitor<'_>) -> quest_qsvt::Result<()>,
	) -> Result<()>
	where
		C: 'r,
	{
		let touched: Option<Sequence> = register.identity();
		self.environment
			.step(Operation::Replay, touched.as_slice(), |step| {
				let admission = self.admit(register, &stream)?;
				step.commit(admission, |admission, effect| {
					self.apply_admitted(effect, register, &admission, &stream)
				})
			})
	}
	/// Admission of one gate on a register run admission already accepted: signed
	/// controls, finite angles and targets, and what the gate may use.
	pub(crate) fn admit_gate(
		&self,
		deployment: RegisterDeployment,
		gate: ReplayGate,
	) -> crate::Result<ExecutionEnvelope> {
		if deployment.is_gpu_accelerated() {
			return Err(crate::Error::Unsupported("CPU replay gate executor on GPU"));
		}
		if gate.control_value & !gate.control_mask != 0
			|| gate.control_mask >= self.count.dimension()
		{
			return Err(crate::Error::Value("invalid replay signed controls"));
		}
		let negative = usize::try_from((gate.control_mask & !gate.control_value).count_ones())
			.map_err(|_| crate::Error::Overflow)?;
		match gate.kind {
			ReplayKind::Phase(angle) => {
				if !angle.is_finite() || gate.target.is_some() {
					return Err(crate::Error::Value("invalid replay scalar phase"));
				}
			}
			ReplayKind::H | ReplayKind::X | ReplayKind::Ry(_) => {
				let target = gate
					.target
					.ok_or(crate::Error::Value("missing replay gate target"))?;
				if target >= self.count.get() || gate.control_mask & (1usize << target) != 0 {
					return Err(crate::Error::Value("invalid replay target/control overlap"));
				}
				if let ReplayKind::Ry(angle) = gate.kind
					&& !angle.is_finite()
				{
					return Err(crate::Error::Value("nonfinite replay rotation"));
				}
			}
		}
		let calls = GateRecipe::lower(action(gate.kind), negative)?.native_calls();
		// A phase flips its negative controls with dense X gates.
		let dense = !matches!(gate.kind, ReplayKind::Phase(_)) || (negative != 0 && calls != 0);
		if dense {
			admit_dense_partition(deployment.local_amplitudes(), 1)?;
		}
		gate_envelope(self.count.get(), calls, deployment).ok_or(crate::Error::Overflow)
	}
	/// Dispatch a gate [`Self::admit_gate`] admitted, under the owner tree's token.
	pub(crate) fn apply_gate(
		&mut self,
		token: &ShapeRunToken<'_>,
		register: &mut Register<'_, StateVector>,
		gate: ReplayGate,
	) -> crate::Result<()> {
		self.stamp
			.verify_token(token, RegisterShape::of(register))?;
		self.admit_gate(register.deployment(), gate)?;
		let controls = self.controls.scratch();
		controls.load(
			(0..self.count.get())
				.filter(|&bit| gate.control_mask & (1usize << bit) != 0)
				.map(|bit| {
					Ok((
						i32::try_from(bit).map_err(|_| crate::Error::Overflow)?,
						gate.control_value & (1usize << bit) != 0,
					))
				}),
			None,
		)?;
		let action = action(gate.kind);
		match action {
			GateAction::GlobalPhase(_) => execution::apply_action(register, action, &[], controls),
			GateAction::Gate(_) => {
				let target = i32::try_from(
					gate.target
						.ok_or(crate::Error::Value("missing replay target"))?,
				)
				.map_err(|_| crate::Error::Overflow)?;
				execution::apply_action(register, action, &[target], controls)
			}
		}
	}
}
/// Control loading, then one full local pass per native call.
fn gate_envelope(
	width: usize,
	calls: usize,
	deployment: RegisterDeployment,
) -> Option<ExecutionEnvelope> {
	let work = calls
		.checked_mul(deployment.local_amplitudes())?
		.checked_mul(64)?
		.checked_add(width.checked_add(1)?.checked_mul(128)?)?;
	ExecutionEnvelope::on_every_rank(work, calls, deployment.nodes())
}
/// Run a stream through `each`, returning the runtime error its visitor cannot carry.
fn visit(
	stream: impl FnOnce(GateVisitor<'_>) -> quest_qsvt::Result<()>,
	mut each: impl FnMut(ReplayGate) -> crate::Result<()>,
) -> Result<()> {
	let mut failure = None;
	let outcome = stream(&mut |gate| {
		each(gate).map_err(|error| {
			failure = Some(error);
			quest_qsvt::Error::Encoding("a replayed gate failed")
		})
	});
	match failure {
		Some(error) => Err(error.into()),
		None => Ok(outcome?),
	}
}
