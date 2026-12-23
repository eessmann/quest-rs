//! Reused checked primitive dispatch for bounded coherent replay sources.
use super::source_transform::ExecutionEnvelope;
use crate::{
	Error, QubitCount, Register, RegisterDeployment, Result, StateVector,
	environment::RuntimeResources,
	execution::{self, NativeControls},
	preparation::{Measured, RegisterShape, Retained, RunToken, Stamp},
};
use quest_qsvt::{ReplayGate, ReplayKind};

impl Retained for NativeControls {
	fn retained_bytes(&self) -> Result<usize> {
		[
			self.wires.retained_bytes()?,
			self.states.retained_bytes()?,
			self.zeros.retained_bytes()?,
			self.phase_targets.retained_bytes()?,
		]
		.into_iter()
		.try_fold(0_usize, usize::checked_add)
		.ok_or(Error::Overflow)
	}
}

/// Admitted control scratch for one environment and complete register width.
/// Source callers independently admit whole-stream work, storage and provenance.
pub struct ReplayGateExecutor<'env> {
	stamp: Stamp<'env>,
	count: QubitCount,
	controls: Measured<'env, NativeControls>,
}
impl<'env> ReplayGateExecutor<'env> {
	/// # Errors
	/// Rejects GPU deployment and insufficient control-scratch resources.
	pub fn new(register: &Register<'env, StateVector>) -> Result<Self> {
		if register.deployment().is_gpu_accelerated() {
			return Err(Error::Unsupported("CPU replay gate executor on GPU"));
		}
		Self::with_resources(register.resources(), register.num_qubits())
	}
	pub(crate) fn with_resources(
		resources: &'env RuntimeResources,
		count: QubitCount,
	) -> Result<Self> {
		let width = count.get();
		let bytes = width
			.checked_mul(
				size_of::<i32>()
					.checked_mul(3)
					.and_then(|n| n.checked_add(size_of::<usize>()))
					.ok_or(Error::Overflow)?,
			)
			.and_then(|n| n.checked_add(size_of::<i32>()))
			.ok_or(Error::Overflow)?;
		Ok(Self {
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
	/// Validate the register's identity, then the gate.
	/// # Errors
	/// A register of another environment or width (`RegisterMismatch`), unsupported
	/// deployment or a malformed primitive.
	pub fn validate(&self, register: &Register<'_, StateVector>, gate: ReplayGate) -> Result<()> {
		self.stamp.admit_run(RegisterShape::of(register))?;
		self.admit_gate(register.deployment(), gate).map(drop)
	}
	/// Admission of one gate on a register run admission already accepted: signed
	/// controls, finite angles and targets, and what the gate may use.
	pub(crate) fn admit_gate(
		&self,
		deployment: RegisterDeployment,
		gate: ReplayGate,
	) -> Result<ExecutionEnvelope> {
		if deployment.is_gpu_accelerated() {
			return Err(Error::Unsupported("CPU replay gate executor on GPU"));
		}
		if gate.control_value & !gate.control_mask != 0
			|| gate.control_mask >= self.count.dimension()
		{
			return Err(Error::Value("invalid replay signed controls"));
		}
		let negative = usize::try_from((gate.control_mask & !gate.control_value).count_ones())
			.map_err(|_| Error::Overflow)?;
		let calls = match gate.kind {
			ReplayKind::Phase(angle) => {
				if !angle.is_finite() || gate.target.is_some() {
					return Err(Error::Value("invalid replay scalar phase"));
				}
				quest_compile::dispatch_recipe::scalar_phase_recipe(angle, negative)?.native_calls()
			}
			ReplayKind::H | ReplayKind::X | ReplayKind::Ry(_) => {
				let target = gate
					.target
					.ok_or(Error::Value("missing replay gate target"))?;
				if target >= self.count.get() || gate.control_mask & (1usize << target) != 0 {
					return Err(Error::Value("invalid replay target/control overlap"));
				}
				if let ReplayKind::Ry(angle) = gate.kind
					&& !angle.is_finite()
				{
					return Err(Error::Value("nonfinite replay rotation"));
				}
				1
			}
		};
		// A phase flips its negative controls with dense X gates.
		let dense = !matches!(gate.kind, ReplayKind::Phase(_)) || (negative != 0 && calls != 0);
		if dense && deployment.is_distributed() && deployment.local_amplitudes() < 2 {
			return Err(Error::Unsupported(
				"dense one-target replay requires two local amplitudes",
			));
		}
		gate_envelope(self.count.get(), calls, deployment).ok_or(Error::Overflow)
	}
	/// Dispatch a single already source-admitted primitive without allocating controls.
	/// # Errors
	/// Rejects a register of another environment or width (`RegisterMismatch`) and
	/// malformed gates before mutation; propagates native dispatch failures.
	pub fn apply(
		&mut self,
		register: &mut Register<'_, StateVector>,
		gate: ReplayGate,
	) -> Result<()> {
		let token = self.stamp.admit_run(RegisterShape::of(register))?;
		self.admit_gate(register.deployment(), gate)?;
		self.apply_admitted(&token, register, gate)
	}
	/// Dispatch a gate [`Self::admit_gate`] admitted, under the owner tree's token.
	pub(crate) fn apply_admitted(
		&mut self,
		token: &RunToken<'_>,
		register: &mut Register<'_, StateVector>,
		gate: ReplayGate,
	) -> Result<()> {
		debug_assert!(
			self.stamp.accepts(token) && token.is_for(RegisterShape::of(register)),
			"a gate runs only on the register its run admission admitted"
		);
		let controls = self.controls.scratch();
		controls.load(
			(0..self.count.get())
				.filter(|&bit| gate.control_mask & (1usize << bit) != 0)
				.map(|bit| {
					Ok((
						i32::try_from(bit).map_err(|_| Error::Overflow)?,
						gate.control_value & (1usize << bit) != 0,
					))
				}),
			None,
		)?;
		match gate.kind {
			ReplayKind::Phase(angle) => execution::phase(register, angle, controls),
			kind => {
				let target =
					i32::try_from(gate.target.ok_or(Error::Value("missing replay target"))?)
						.map_err(|_| Error::Overflow)?;
				let gate = match kind {
					ReplayKind::H => quest_compile::BoundGate::H,
					ReplayKind::X => quest_compile::BoundGate::X,
					ReplayKind::Ry(angle) => quest_compile::BoundGate::Ry(angle),
					ReplayKind::Phase(_) => return Err(Error::Value("invalid replay primitive")),
				};
				execution::apply_gate(register, &gate, &[target], controls)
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

#[cfg(all(feature = "mpi", quest_native_mpi))]
mod collective {
	use super::{Error, ReplayGate, ReplayGateExecutor, ReplayKind, Result};
	use crate::collective::{CollectiveRegister, ExecutionContext, Operation};
	/// Collective checked primitive executor. Every participant calls in the same order.
	pub struct CollectiveReplayGateExecutor<'env> {
		inner: ReplayGateExecutor<'env>,
	}
	impl<'env> CollectiveReplayGateExecutor<'env> {
		/// # Errors
		/// Collectively rejects unsupported deployment and scratch admission failure.
		pub fn new(register: &CollectiveRegister<'env, '_, '_>) -> Result<Self> {
			register
				.environment
				.step(Operation::ReplayExecutor, &[register.identity()], |step| {
					let inner = ReplayGateExecutor::new(&register.inner)?;
					step.commit(inner, |inner, _| Ok(Self { inner }))
				})
		}
		/// # Errors
		/// Collectively rejects primitive/identity mismatch before mutation. Native failure aborts.
		pub fn apply(
			&mut self,
			register: &mut CollectiveRegister<'env, '_, '_>,
			gate: ReplayGate,
		) -> Result<()> {
			let environment = register.environment;
			environment.step(Operation::ReplayGate, &[register.identity()], |step| {
				let (kind, angle) = match gate.kind {
					ReplayKind::H => (0, 0),
					ReplayKind::X => (1, 0),
					ReplayKind::Ry(a) => (2, a.to_bits()),
					ReplayKind::Phase(a) => (3, a.to_bits()),
				};
				let words = [
					kind,
					angle,
					u64::try_from(gate.target.unwrap_or(usize::MAX))
						.map_err(|_| Error::Overflow)?,
					u64::try_from(gate.control_mask).map_err(|_| Error::Overflow)?,
					u64::try_from(gate.control_value).map_err(|_| Error::Overflow)?,
				];
				let mut payload = [0; 40];
				for (word, bytes) in words.into_iter().zip(payload.as_chunks_mut::<8>().0) {
					bytes.copy_from_slice(&word.to_le_bytes());
				}
				step.require_equal(&payload);
				self.inner.validate(&register.inner, gate)?;
				step.commit((), |(), _| self.inner.apply(&mut register.inner, gate))
			})
		}
	}
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub use collective::CollectiveReplayGateExecutor;
