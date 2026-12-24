//! Prepared distributed amplitude coefficient owner and replay execution.
use super::shard::{
	AmplitudeStep, DistributedPreparationLimits, DistributedPreparationResources, Level, capacity,
};
use super::wire::broadcast;
use crate::{
	Error, Result,
	collective::{
		CollectiveEnvironment, CollectiveRegister, ExecutionContext, NativeRegister, Operation,
		Sequence,
	},
	environment::Reservation,
	preparation::NumericalStamp,
	qsvt::replay_native::{ReplayAdmission, ReplayGateExecutor},
};
use quest_qsvt::replay::ReplayGate;
use quest_qsvt::state_preparation::{map_preparation_gate, visit_preparation_gates};

type AmplitudeExecutor<'env, 'comm, 'runtime> =
	ReplayGateExecutor<'env, CollectiveEnvironment<'comm, 'runtime>>;

/// Environment-bound immutable coefficient owner, norm, identity and reusable bounded buffers.
pub struct PreparedAmplitudes<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	id: Sequence,
	logical: usize,
	dimension: usize,
	rank: usize,
	parts: usize,
	levels: Vec<Level>,
	norm: f64,
	phase: f64,
	identity: [u64; 2],
	resources: DistributedPreparationResources,
	limits: DistributedPreparationLimits,
	/// Environment, state vectors of any width, and the frozen fingerprint.
	stamp: NumericalStamp<'env>,
	send: Vec<u8>,
	receive: Vec<u8>,
	_reservation: Reservation<'env>,
}
impl<'env, 'comm, 'runtime> PreparedAmplitudes<'env, 'comm, 'runtime> {
	#[expect(
		clippy::too_many_arguments,
		reason = "Constructs the admitted immutable owner with all retained tables and buffers"
	)]
	pub(super) const fn new(
		environment: &'env CollectiveEnvironment<'comm, 'runtime>,
		id: Sequence,
		logical: usize,
		dimension: usize,
		rank: usize,
		parts: usize,
		levels: Vec<Level>,
		norm: f64,
		phase: f64,
		identity: [u64; 2],
		resources: DistributedPreparationResources,
		limits: DistributedPreparationLimits,
		stamp: NumericalStamp<'env>,
		send: Vec<u8>,
		receive: Vec<u8>,
		reservation: Reservation<'env>,
	) -> Self {
		Self {
			environment,
			id,
			logical,
			dimension,
			rank,
			parts,
			levels,
			norm,
			phase,
			identity,
			resources,
			limits,
			stamp,
			send,
			receive,
			_reservation: reservation,
		}
	}
	#[must_use]
	pub const fn norm(&self) -> f64 {
		self.norm
	}
	#[must_use]
	/// Deterministic input/table fingerprints, not a cryptographic or numerical certificate.
	pub const fn source_identity(&self) -> [u64; 2] {
		self.identity
	}
	#[must_use]
	pub const fn resources(&self) -> DistributedPreparationResources {
		self.resources
	}
	fn admit(
		&self,
		step: &mut AmplitudeStep<'_, '_, '_>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
		width: Option<usize>,
	) -> Result<()> {
		if targets.len() != self.levels.len() || value & !mask != 0 {
			return Err(Error::Value("amplitude replay operands"));
		}
		let mut occupied = mask;
		for &target in targets {
			let bit = 1usize
				.checked_shl(u32::try_from(target).map_err(|_| Error::Overflow)?)
				.ok_or(Error::Overflow)?;
			if occupied & bit != 0 || width.is_some_and(|w| target >= w) {
				return Err(Error::Value("amplitude replay overlap/width"));
			}
			occupied |= bit;
		}
		if width.is_some_and(|w| {
			mask >= 1usize
				.checked_shl(u32::try_from(w).unwrap_or(u32::MAX))
				.unwrap_or(0)
		}) {
			return Err(Error::Value("amplitude replay control width"));
		}
		for word in [
			self.identity[0],
			self.identity[1],
			self.norm.to_bits(),
			self.phase.to_bits(),
		] {
			step.require_equal(&word.to_le_bytes());
		}
		for word in [
			self.logical,
			self.dimension,
			mask,
			value,
			usize::from(adjoint),
			width.unwrap_or(usize::MAX),
		]
		.into_iter()
		.chain(targets.iter().copied())
		{
			step.require_equal(
				&u64::try_from(word)
					.map_err(|_| Error::Overflow)?
					.to_le_bytes(),
			);
		}
		capacity(
			step,
			&self.environment.resources,
			8192,
			self.limits,
			self.environment.node_placement(),
		)
	}
	fn replay(
		&mut self,
		lane: &mut crate::collective::MpiCollectiveLane<'_>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> quest_qsvt::Result<()>,
	) -> quest_qsvt::Result<()> {
		visit_preparation_gates(
			self.levels.len(),
			self.phase,
			adjoint,
			&mut |depth, is_z, index| {
				let (owner, offset) = Level::owner_index(1usize << depth, self.parts, index)
					.map_err(|_| quest_qsvt::Error::Encoding("amplitude coefficient ownership"))?;
				let packet = self
					.receive
					.get_mut(..8)
					.ok_or(quest_qsvt::Error::Encoding("amplitude receive buffer"))?;
				if self.rank == owner {
					let level = self
						.levels
						.get(depth)
						.ok_or(quest_qsvt::Error::Encoding("amplitude table level"))?;
					let word = (if is_z { &level.z } else { &level.y })
						.get(offset)
						.ok_or(quest_qsvt::Error::Encoding("amplitude table coefficient"))?
						.to_le_bytes();
					let send = self
						.send
						.get_mut(..8)
						.ok_or(quest_qsvt::Error::Encoding("amplitude send buffer"))?;
					send.copy_from_slice(&word);
					packet.copy_from_slice(send);
				} else {
					packet.fill(0);
				}
				broadcast(lane, owner, packet)
					.map_err(|_| quest_qsvt::Error::Encoding("amplitude coefficient transport"))?;
				Ok(f64::from_le_bytes(packet.try_into().map_err(|_| {
					quest_qsvt::Error::Encoding("amplitude scalar packet")
				})?))
			},
			&mut |gate| visitor(map_preparation_gate(gate, targets, mask, value)?),
		)
	}
	/// Collectively stream a bounded primitive replay from frozen distributed coefficients.
	/// # Errors
	/// Rejects a changed numerical configuration (`ConfigurationChanged`) and
	/// metadata/layout/capacity before emission. Any subsequent visitor or transport failure aborts MPI.
	pub fn visit_mapped_gates(
		&mut self,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> quest_qsvt::Result<()>,
	) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::AmplitudeVisit, &[self.id], |step| {
			// No register: the frozen fingerprint is the whole run admission.
			self.stamp
				.admit_environment(&self.stamp.environment().fingerprint()?)?;
			self.admit(step, targets, mask, value, adjoint, None)?;
			step.commit((), |(), effect| {
				self.replay(&mut effect.lane(), targets, mask, value, adjoint, visitor)
					.map_err(|_| Error::Value("amplitude visitor failed after replay entry"))
			})
		})
	}
	/// Run admission against the register, then layout, capacity, replay work and every
	/// gate of the stream.
	fn admit_replay(
		&self,
		step: &mut AmplitudeStep<'_, '_, '_>,
		register: &CollectiveRegister<'_, 'comm, 'runtime>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
	) -> Result<(
		AmplitudeExecutor<'env, 'comm, 'runtime>,
		ReplayAdmission<'env>,
	)> {
		self.stamp
			.admit_run(register.shape(), &self.stamp.environment().fingerprint()?)?;
		step.require_equal(&self.id.get().to_le_bytes());
		step.require_equal(&register.id.get().to_le_bytes());
		let width = register.num_qubits().get();
		let executor =
			ReplayGateExecutor::prepare_locally(self.environment, register.num_qubits())?;
		self.admit(step, targets, mask, value, adjoint, Some(width))?;
		let dispatches = self
			.resources
			.elementary_gates
			.checked_mul(
				width
					.checked_mul(2)
					.and_then(|n| n.checked_add(1))
					.ok_or(Error::Overflow)?,
			)
			.ok_or(Error::Overflow)?;
		let work = self
			.resources
			.elementary_gates
			.checked_mul(width.checked_add(1).ok_or(Error::Overflow)?)
			.and_then(|n| n.checked_add(self.resources.query_work))
			.ok_or(Error::Overflow)?;
		if dispatches > self.limits.max_native_dispatches || work > self.limits.max_query_work {
			return Err(Error::Value("amplitude native replay work budget"));
		}
		// Only the effect may move coefficients between ranks. Preparation proved them
		// finite, and no gate's validity or cost depends on another property of its angle,
		// so a zero stands in for each.
		let admission = executor
			.admit(register, |visit| {
				visit_preparation_gates(
					self.levels.len(),
					self.phase,
					adjoint,
					&mut |_, _, _| Ok(0.),
					&mut |gate| visit(map_preparation_gate(gate, targets, mask, value)?),
				)
			})
			.map_err(replay_error)?;
		Ok((executor, admission))
	}
	/// Collectively check complete native replay admission without changing state or coefficients.
	///
	/// Checks the same owner, layout, limits, live capacity, native partition and
	/// ephemeral executor reservation as `apply`; releases scratch before returning.
	/// Actual `apply` repeats admission, so callers must not introduce new resource
	/// owners or change numerical settings between preflight and replay.
	/// # Errors
	/// Collectively rejects any native replay admission failure before mutation: a
	/// register of another environment (`RegisterMismatch`), a changed numerical
	/// configuration (`ConfigurationChanged`), layout, capacity or replay work.
	pub fn admit_apply(
		&self,
		register: &CollectiveRegister<'_, 'comm, 'runtime>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
	) -> Result<()> {
		self.environment
			.step(Operation::AmplitudeAdmitApply, &[], |step| {
				let admitted = self.admit_replay(step, register, targets, mask, value, adjoint)?;
				drop(admitted);
				step.commit((), |(), _| Ok(()))
			})
	}

	/// Replay a full coherent preparation or its adjoint using checked native primitives.
	/// # Errors
	/// Collectively rejects, before mutation, a register of another environment
	/// (`RegisterMismatch`), a changed numerical configuration (`ConfigurationChanged`)
	/// and layout/budget mismatch; subsequent failure is fatal.
	pub fn apply(
		&mut self,
		register: &mut CollectiveRegister<'_, 'comm, 'runtime>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
	) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::AmplitudeApply, &[], |step| {
			let admitted = self.admit_replay(step, register, targets, mask, value, adjoint)?;
			step.commit(admitted, |(mut executor, admission), effect| {
				let native = effect.register(register);
				executor
					.apply_native(native, &admission, |visit| {
						self.replay(&mut effect.lane(), targets, mask, value, adjoint, visit)
					})
					.map_err(replay_error)
			})
		})
	}
}
/// The runtime error behind a failed replay.
fn replay_error(error: crate::qsvt::Error) -> Error {
	match error {
		crate::qsvt::Error::Runtime(error) => error,
		_ => Error::Value("amplitude native replay failed"),
	}
}
