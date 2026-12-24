//! Collective step protocol engine, handshake verification and abort logging.
use super::CommonInput;
#[cfg(all(feature = "mpi", quest_native_mpi))]
use super::frame::{FRAME_WORDS, Frame};
use crate::collective::{Operation, Rejection, RejectionCause, Sequence};
use sha2::{Digest, Sha256};
use std::{
	cell::{Cell, RefCell},
	fmt::Display,
	marker::PhantomData,
	sync::{Mutex, PoisonError},
};

/// The mode of the innermost step open on this thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
	Admission,
	Effect,
}

#[derive(Clone, Copy)]
struct Active {
	operation: Operation,
	sequence: u64,
	mode: Mode,
}

thread_local! {
	/// Steps open on this thread, innermost last. Collective owners never leave
	/// their initializing thread, so this is the order of steps on every owner.
	static ACTIVE: RefCell<Vec<Active>> = const { RefCell::new(Vec::new()) };
}

/// The innermost open step on this thread, for the panic hook's log line.
pub fn innermost() -> Option<(Operation, Sequence)> {
	ACTIVE
		.try_with(|active| {
			active
				.try_borrow()
				.ok()
				.and_then(|active| active.last().map(|a| (a.operation, Sequence(a.sequence))))
		})
		.ok()
		.flatten()
}

/// Which adapter runs the step.
#[derive(Clone, Copy)]
pub enum Transport<'s> {
	/// A plain `Environment`: a single process, so every agreement is the identity.
	Identity(PhantomData<&'s ()>),
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	Mpi(crate::collective::mpi::Coordination<'s>),
}
impl Transport<'_> {
	pub(super) const fn rank(self) -> usize {
		match self {
			Self::Identity(_) => 0,
			#[cfg(all(feature = "mpi", quest_native_mpi))]
			Self::Mpi(coordination) => coordination.rank(),
		}
	}
	pub(super) const fn ranks(self) -> usize {
		match self {
			Self::Identity(_) => 1,
			#[cfg(all(feature = "mpi", quest_native_mpi))]
			Self::Mpi(coordination) => coordination.ranks(),
		}
	}
	pub(super) const fn is_identity(self) -> bool {
		matches!(self, Self::Identity(_))
	}
}

/// Log one line, then end the job. ADR-0003: every abort logs rank, operation and cause.
pub fn abort_job(
	transport: Transport<'_>,
	operation: Operation,
	sequence: Sequence,
	cause: impl Display,
) -> ! {
	log_abort(transport.rank(), Some((operation, sequence)), cause);
	match transport {
		Transport::Identity(_) => std::process::abort(),
		#[cfg(all(feature = "mpi", quest_native_mpi))]
		Transport::Mpi(_) => quest_sys::mpi::abort_job(),
	}
}

/// Whether this process has logged its abort.
static LOGGED: Mutex<bool> = Mutex::new(false);

/// Log this process's one abort line. When several threads abort together, the first
/// logs its cause. The others wait here until that line is written, so that none of
/// them ends the job before it.
pub fn log_abort(rank: usize, step: Option<(Operation, Sequence)>, cause: impl Display) {
	use std::io::Write as _;
	let line = match step {
		Some((operation, sequence)) => {
			format!("quest: job abort on rank {rank} in {operation:?} {sequence}: {cause}\n")
		}
		None => format!("quest: job abort on rank {rank} outside any step: {cause}\n"),
	};
	let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
	if !std::mem::replace(&mut *logged, true) {
		// A failed write cannot be reported anywhere; the abort still proceeds.
		let _ = std::io::stderr().lock().write_all(line.as_bytes());
	}
}

/// What one step needs from the owner it was opened on.
pub struct StepContext<'c> {
	pub(crate) counter: &'c Cell<u64>,
	pub(crate) transport: Transport<'c>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
	Intermediate,
	Final,
	Exchange,
	/// Cast by the step itself when admission returned early: issue #2's missing vote.
	Leave,
}
impl Kind {
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	pub(super) const fn code(self) -> Option<u64> {
		match self {
			Self::Intermediate => Some(1),
			Self::Final => Some(2),
			Self::Exchange => Some(3),
			Self::Leave => None,
		}
	}
}

#[derive(Clone, Copy)]
enum State {
	Open,
	Rejected(Rejection),
	Committed,
}

enum Verdict {
	Proceed { maximum: u64 },
	Rejected(RejectionCause),
}

pub struct Engine<'s> {
	transport: Transport<'s>,
	operation: Operation,
	sequence: u64,
	resources: u64,
	phase: u64,
	state: State,
	common: Option<Sha256>,
	pending_maximum: u64,
	reduced_maximum: u64,
	nested_in_effect: bool,
}

impl<'s> Engine<'s> {
	/// Consume this communicator's next sequence number. This does not communicate:
	/// the handshake rides on the step's first agreement.
	pub(super) fn open(
		context: &StepContext<'s>,
		operation: Operation,
		touches: &[Sequence],
	) -> Self {
		let sequence = context.counter.get();
		let parent = ACTIVE.with_borrow_mut(|active| {
			let parent = active.last().copied();
			active.push(Active {
				operation,
				sequence,
				mode: Mode::Admission,
			});
			parent
		});
		let mut resources = Sha256::new();
		for touched in touches {
			resources.update(touched.0.to_le_bytes());
		}
		let resources: [u8; 32] = resources.finalize().into();
		let engine = Self {
			transport: context.transport,
			operation,
			sequence,
			resources: resources
				.first_chunk::<8>()
				.map_or(0, |word| u64::from_le_bytes(*word)),
			phase: 0,
			state: State::Open,
			common: None,
			pending_maximum: 0,
			reduced_maximum: 0,
			nested_in_effect: parent.is_some_and(|p| p.mode == Mode::Effect),
		};
		if let Some(parent) = parent.filter(|p| p.mode == Mode::Admission) {
			engine.abort(format!(
				"a step was opened during the admission of {:?} {}",
				parent.operation,
				Sequence(parent.sequence)
			));
		}
		match sequence.checked_add(1) {
			Some(next) => context.counter.set(next),
			None => engine.abort("the communicator's sequence numbers are exhausted"),
		}
		engine
	}

	pub(crate) const fn sequence(&self) -> Sequence {
		Sequence(self.sequence)
	}
	pub(crate) const fn transport(&self) -> Transport<'s> {
		self.transport
	}
	pub(super) const fn operation(&self) -> Operation {
		self.operation
	}
	/// The operation and sequence number an abort's log line names.
	pub(crate) const fn identity(&self) -> (Operation, Sequence) {
		(self.operation, self.sequence())
	}
	pub(super) const fn set_pending_maximum(&mut self, value: u64) {
		self.pending_maximum = value;
	}
	pub(super) const fn reduced_maximum(&self) -> u64 {
		self.reduced_maximum
	}
	pub(crate) fn abort(&self, cause: impl Display) -> ! {
		abort_job(self.transport, self.operation, self.sequence(), cause)
	}

	fn common(&mut self) -> Option<&mut Sha256> {
		if self.transport.is_identity() {
			return None;
		}
		Some(self.common.get_or_insert_with(Sha256::new))
	}

	pub(super) fn require_equal(&mut self, bytes: &[u8]) {
		if let Some(digest) = self.common() {
			digest.update([0]);
			digest.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
			digest.update(bytes);
		}
	}

	pub(super) fn require_equal_with(&mut self, encode: impl FnOnce(&mut CommonInput<'_>)) {
		let Some(digest) = self.common() else {
			return;
		};
		digest.update([1]);
		let mut sink = CommonInput { digest, written: 0 };
		encode(&mut sink);
		let CommonInput { digest, written } = sink;
		digest.update(written.to_le_bytes());
	}

	fn round(&mut self, kind: Kind, vote: bool) -> Verdict {
		let common = self.common.take();
		let maximum = std::mem::take(&mut self.pending_maximum);
		match self.transport {
			Transport::Identity(_) => {
				let _ = (kind, common);
				if vote {
					Verdict::Proceed { maximum }
				} else {
					Verdict::Rejected(RejectionCause::AnotherRank)
				}
			}
			#[cfg(all(feature = "mpi", quest_native_mpi))]
			Transport::Mpi(coordination) => {
				let digest: Option<[u8; 32]> = vote.then(|| {
					let digest: [u8; 32] = common.unwrap_or_default().finalize().into();
					digest
				});
				let frame = Frame::new(
					vote,
					self.operation.code(),
					self.sequence,
					self.resources,
					self.phase,
					kind.code(),
					digest,
					if vote { maximum } else { 0 },
				);
				let reduced = coordination.reduce_min(frame.words());
				self.verdict(&frame, &reduced)
			}
		}
	}

	#[cfg(all(feature = "mpi", quest_native_mpi))]
	fn verdict(&self, frame: &Frame, reduced: &[u64; FRAME_WORDS]) -> Verdict {
		let pair = |at: usize| {
			(
				reduced.get(at).copied().unwrap_or(0),
				reduced.get(at.saturating_add(1)).copied().unwrap_or(0),
			)
		};
		let equal = |(low, not_high): (u64, u64)| low == !not_high;
		let other =
			|own: u64, (low, not_high): (u64, u64)| if low == own { !not_high } else { low };
		let handshake = [1, 3, 5, 7];
		if !handshake.into_iter().all(|at| equal(pair(at))) {
			let operation = other(frame.operation, pair(1));
			let operation = Operation::from_code(operation)
				.map_or_else(|| format!("operation {operation}"), |o| format!("{o:?}"));
			self.abort(format!(
				"handshake mismatch: this rank is in {:?} {} phase {} (resources {:#x}), \
				 another rank is in {operation} {} phase {} (resources {:#x})",
				self.operation,
				Sequence(self.sequence),
				self.phase,
				self.resources,
				Sequence(other(frame.sequence, pair(3))),
				other(frame.phase, pair(7)),
				other(frame.resources, pair(5)),
			));
		}
		let (kind_low, kind_not_high) = pair(9);
		let every_rank_left = kind_low == u64::MAX && kind_not_high == u64::MAX;
		if !every_rank_left && !equal((kind_low, kind_not_high)) {
			self.abort(format!(
				"phase structure differs between ranks at phase {}: one rank ends its admission \
				 here while another agrees again",
				self.phase
			));
		}
		if reduced.first().copied() != Some(1) {
			return Verdict::Rejected(RejectionCause::AnotherRank);
		}
		if ![11, 13, 15, 17].into_iter().all(|at| equal(pair(at))) {
			return Verdict::Rejected(RejectionCause::CommonInputsDiffer);
		}
		Verdict::Proceed {
			maximum: !reduced.get(19).copied().unwrap_or(u64::MAX),
		}
	}

	fn reject(&mut self, cause: RejectionCause) -> Rejection {
		let rejection = Rejection {
			operation: self.operation,
			sequence: self.sequence(),
			cause,
		};
		self.state = State::Rejected(rejection);
		if self.nested_in_effect && !self.transport.is_identity() {
			self.abort(format!(
				"a step nested in a native effect was rejected: {rejection}"
			));
		}
		rejection
	}

	pub(super) fn agree<T, E: From<Rejection>>(
		&mut self,
		local: Result<T, E>,
		kind: Kind,
	) -> Result<T, E> {
		match self.state {
			State::Rejected(rejection) => return Err(rejection.into()),
			State::Committed => self.abort("an agreement after the commit point"),
			State::Open => {}
		}
		match self.round(kind, local.is_ok()) {
			Verdict::Proceed { maximum } => {
				self.reduced_maximum = maximum;
				self.phase = self.phase.saturating_add(1);
				local
			}
			Verdict::Rejected(cause) => {
				let rejection = self.reject(cause);
				local.and(Err(rejection.into()))
			}
		}
	}

	/// The step's own "no" vote when admission returned early. It meets whichever
	/// agreement the peers are in: a `Leave` frame matches every phase kind.
	fn leave(&mut self) {
		if matches!(self.state, State::Open) {
			let _ = self.round(Kind::Leave, false);
			self.reject(RejectionCause::AnotherRank);
		}
	}

	pub(super) fn commit_point<E: From<Rejection>>(&mut self) -> Result<(), E> {
		self.agree(Ok(()), Kind::Final)?;
		self.state = State::Committed;
		ACTIVE.with_borrow_mut(|active| {
			if let Some(innermost) = active.last_mut() {
				innermost.mode = Mode::Effect;
			}
		});
		Ok(())
	}

	pub(super) fn finish<U, E: From<Rejection> + Display>(
		&mut self,
		result: Result<U, E>,
	) -> Result<U, E> {
		match (self.state, result) {
			(State::Committed, Ok(value)) => Ok(value),
			(State::Committed, Err(error)) => {
				if self.transport.is_identity() {
					Err(error)
				} else {
					self.abort(format!("failure after the commit point: {error}"))
				}
			}
			(State::Rejected(rejection), Ok(_)) => Err(rejection.into()),
			(State::Rejected(_), Err(error)) => Err(error),
			(State::Open, Err(error)) => {
				self.leave();
				Err(error)
			}
			(State::Open, Ok(_)) => {
				self.abort("admission returned without reaching its commit point")
			}
		}
	}
}

impl Drop for Engine<'_> {
	fn drop(&mut self) {
		ACTIVE.with_borrow_mut(|active| {
			active.pop();
		});
	}
}
