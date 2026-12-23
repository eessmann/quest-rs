//! The protocol engine behind every collective step, shared by both adapters.
//!
//! Under MPI, every agreement is one fixed-size `MPI_MIN` all-reduce. It carries
//! the handshake (operation, sequence number, resource identities, phase index),
//! the phase kind, the vote, the common-input digest and a maximum. Equality is
//! checked by reducing each word `x` together with `!x`: every rank contributed the
//! same `x` exactly when `min(x) == !min(!x)`. So the frame needs no second
//! reduction, and every rank derives the same verdict from the same reduced frame.
#![cfg_attr(
	not(all(feature = "mpi", quest_native_mpi)),
	expect(
		dead_code,
		reason = "the frame and the exchange belong to the MPI adapter"
	)
)]
use super::{Operation, Rejection, RejectionCause, Sequence};
use sha2::{Digest, Sha256};
use std::{
	cell::{Cell, RefCell},
	fmt::Display,
	io,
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
	Mpi(super::mpi::Coordination<'s>),
}
impl Transport<'_> {
	const fn rank(self) -> usize {
		match self {
			Self::Identity(_) => 0,
			#[cfg(all(feature = "mpi", quest_native_mpi))]
			Self::Mpi(coordination) => coordination.rank(),
		}
	}
	const fn ranks(self) -> usize {
		match self {
			Self::Identity(_) => 1,
			#[cfg(all(feature = "mpi", quest_native_mpi))]
			Self::Mpi(coordination) => coordination.ranks(),
		}
	}
	const fn is_identity(self) -> bool {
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
	use io::Write as _;
	let line = match step {
		Some((operation, sequence)) => {
			format!("quest: job abort on rank {rank} in {operation:?} {sequence}: {cause}\n")
		}
		None => format!("quest: job abort on rank {rank} outside any step: {cause}\n"),
	};
	let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
	if !std::mem::replace(&mut *logged, true) {
		// A failed write cannot be reported anywhere; the abort still proceeds.
		let _ = io::stderr().lock().write_all(line.as_bytes());
	}
}

/// What one step needs from the owner it was opened on.
pub struct StepContext<'c> {
	pub(crate) counter: &'c Cell<u64>,
	pub(crate) transport: Transport<'c>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	Intermediate,
	Final,
	Exchange,
	/// Cast by the step itself when admission returned early: issue #2's missing vote.
	Leave,
}
impl Kind {
	const fn code(self) -> Option<u64> {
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
	fn open(context: &StepContext<'s>, operation: Operation, touches: &[Sequence]) -> Self {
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
	/// The operation and sequence number an abort's log line names.
	pub(crate) const fn identity(&self) -> (Operation, Sequence) {
		(self.operation, self.sequence())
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

	fn require_equal(&mut self, bytes: &[u8]) {
		if let Some(digest) = self.common() {
			digest.update([0]);
			digest.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
			digest.update(bytes);
		}
	}

	fn require_equal_with(&mut self, encode: impl FnOnce(&mut CommonInput<'_>)) {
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
				let frame = Frame {
					vote,
					operation: self.operation.code(),
					sequence: self.sequence,
					resources: self.resources,
					phase: self.phase,
					kind: kind.code(),
					digest,
					maximum: if vote { maximum } else { 0 },
				};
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

	fn agree<T, E: From<Rejection>>(&mut self, local: Result<T, E>, kind: Kind) -> Result<T, E> {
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

	fn commit_point<E: From<Rejection>>(&mut self) -> Result<(), E> {
		self.agree(Ok(()), Kind::Final)?;
		self.state = State::Committed;
		ACTIVE.with_borrow_mut(|active| {
			if let Some(innermost) = active.last_mut() {
				innermost.mode = Mode::Effect;
			}
		});
		Ok(())
	}

	fn finish<U, E: From<Rejection> + Display>(&mut self, result: Result<U, E>) -> Result<U, E> {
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

#[cfg(all(feature = "mpi", quest_native_mpi))]
pub const FRAME_WORDS: usize = 20;

#[cfg(all(feature = "mpi", quest_native_mpi))]
struct Frame {
	vote: bool,
	operation: u64,
	sequence: u64,
	resources: u64,
	phase: u64,
	kind: Option<u64>,
	digest: Option<[u8; 32]>,
	maximum: u64,
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
impl Frame {
	/// `[vote, op, !op, seq, !seq, res, !res, phase, !phase, kind, !kind,
	/// d0, !d0, d1, !d1, d2, !d2, d3, !d3, !max]`. A word a rank does not
	/// contribute is `u64::MAX`, the identity of `MPI_MIN`.
	fn words(&self) -> [u64; FRAME_WORDS] {
		let mut words = [u64::MAX; FRAME_WORDS];
		let mut slots = words.iter_mut();
		let mut put = |value: u64| {
			if let Some(slot) = slots.next() {
				*slot = value;
			}
		};
		put(u64::from(self.vote));
		for value in [self.operation, self.sequence, self.resources, self.phase] {
			put(value);
			put(!value);
		}
		let kind = self.kind.map_or([u64::MAX; 2], |kind| [kind, !kind]);
		kind.into_iter().for_each(&mut put);
		match self.digest {
			Some(digest) => {
				for chunk in digest.as_chunks::<8>().0 {
					let value = u64::from_le_bytes(*chunk);
					put(value);
					put(!value);
				}
			}
			None => {
				for _ in 0..8 {
					put(u64::MAX);
				}
			}
		}
		put(!self.maximum);
		words
	}
}

/// A byte sink for a streamed common input; see [`Step::require_equal_with`].
pub struct CommonInput<'a> {
	digest: &'a mut Sha256,
	written: u64,
}
impl CommonInput<'_> {
	/// Append bytes to this common input.
	pub fn write_bytes(&mut self, bytes: &[u8]) {
		self.digest.update(bytes);
		self.written = self
			.written
			.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
	}
	/// Append a `usize`, which is never wider than 64 bits on a supported target.
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(crate) fn write_word(&mut self, value: usize) {
		self.write_bytes(&u64::try_from(value).unwrap_or(u64::MAX).to_le_bytes());
	}
	/// Append the exact bits of a real number.
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(crate) fn write_float(&mut self, value: f64) {
		self.write_bytes(&value.to_bits().to_le_bytes());
	}
}
impl io::Write for CommonInput<'_> {
	fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
		self.write_bytes(bytes);
		Ok(bytes.len())
	}
	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

/// One collective step's admission, borrowed only inside its closure.
///
/// `S` is the owner the step was opened on. The step cannot leave its closure, and
/// the closure can only finish by returning an `Err` (a rejection) or the
/// [`Committed`] token that [`Step::commit`] makes.
pub struct Step<'s, S: ?Sized> {
	pub(crate) engine: Engine<'s>,
	_scope: PhantomData<*const S>,
	_brand: PhantomData<Cell<&'s ()>>,
}

/// Proof that a step passed its commit point and ran its native effect.
#[must_use = "a step's admission must return the token its commit made"]
pub struct Committed<'s, U> {
	value: U,
	_brand: PhantomData<Cell<&'s ()>>,
}

/// The native effect's token. Only [`Step::commit`] makes one.
///
/// It carries the step's sequence number, native register access and, under MPI,
/// the exchange lane.
pub struct Effect<'s, S: ?Sized> {
	pub(crate) transport: Transport<'s>,
	operation: Operation,
	sequence: Sequence,
	_scope: PhantomData<*const S>,
	_brand: PhantomData<Cell<&'s ()>>,
}

impl<S: ?Sized> Effect<'_, S> {
	/// The committed step's sequence number: the identity of any resource it creates.
	#[must_use]
	pub const fn sequence(&self) -> Sequence {
		self.sequence
	}
	pub(crate) fn abort(&self, cause: impl Display) -> ! {
		abort_job(self.transport, self.operation, self.sequence, cause)
	}
	pub(crate) const fn identity(&self) -> (Operation, Sequence) {
		(self.operation, self.sequence)
	}
}

impl<'s, S: ?Sized> Step<'s, S> {
	/// This rank's index in the step's communicator. Known without communicating.
	#[must_use]
	pub const fn rank(&self) -> usize {
		self.engine.transport.rank()
	}
	/// The communicator's size. Known without communicating, so asking cannot hang.
	#[must_use]
	pub const fn ranks(&self) -> usize {
		self.engine.transport.ranks()
	}
	/// This step's sequence number in its communicator's order.
	#[must_use]
	pub const fn sequence(&self) -> Sequence {
		self.engine.sequence()
	}
	/// These bytes are a common input: they must be equal on every rank. They are
	/// compared as a digest at the next agreement; unequal inputs are a rejection.
	pub fn require_equal(&mut self, bytes: &[u8]) {
		self.engine.require_equal(bytes);
	}
	/// Stream a common input into its digest, for encodings too large to buffer. On a
	/// single process there is nothing to compare, so `encode` is never called.
	pub fn require_equal_with(&mut self, encode: impl FnOnce(&mut CommonInput<'_>)) {
		self.engine.require_equal_with(encode);
	}
	/// End a phase. A local `Err` is this rank's "no" vote and comes back unchanged;
	/// its peers receive a [`Rejection`]. Once rejected, later agreements return the
	/// rejection without communicating.
	///
	/// # Errors
	/// This rank's own error, or a rejection by another rank.
	pub fn agree<T, E: From<Rejection>>(&mut self, local: Result<T, E>) -> Result<T, E> {
		self.engine.agree(local, Kind::Intermediate)
	}
	/// End a phase, and receive the maximum of `local` over every rank from the same
	/// reduction.
	///
	/// # Errors
	/// A rejection by another rank.
	pub fn agree_max(&mut self, local: usize) -> Result<usize, Rejection> {
		self.engine.pending_maximum = u64::try_from(local).unwrap_or(u64::MAX);
		self.engine.agree(Ok(()), Kind::Intermediate)?;
		Ok(usize::try_from(self.engine.reduced_maximum).unwrap_or(usize::MAX))
	}
	/// The last agreement, then the commit point, then the native effect. No caller
	/// code runs between the commit point and the effect.
	///
	/// Under MPI an `Err` from the effect is a job abort. On a single process it is
	/// returned, and any register the effect touched is unspecified.
	///
	/// # Errors
	/// A rejection at the last agreement, or (single process only) the effect's error.
	pub fn commit<A, U, E>(
		&mut self,
		admitted: A,
		effect: impl FnOnce(A, &mut Effect<'s, S>) -> Result<U, E>,
	) -> Result<Committed<'s, U>, E>
	where
		E: From<Rejection> + Display,
	{
		self.engine.commit_point::<E>()?;
		let mut token = Effect {
			transport: self.engine.transport,
			operation: self.engine.operation,
			sequence: self.engine.sequence(),
			_scope: PhantomData,
			_brand: PhantomData,
		};
		match effect(admitted, &mut token) {
			Ok(value) => Ok(Committed {
				value,
				_brand: PhantomData,
			}),
			Err(error) if self.engine.transport.is_identity() => Err(error),
			Err(error) => self
				.engine
				.abort(format!("failure after the commit point: {error}")),
		}
	}
}

#[cfg(all(feature = "mpi", quest_native_mpi))]
impl<S: ?Sized> Step<'_, S> {
	/// Run a pre-exchange agreement, so that no rank enters the exchange while a
	/// peer has already left the step.
	pub(crate) fn enter_exchange(&mut self) -> Result<(), Rejection> {
		self.engine.agree(Ok(()), Kind::Exchange)
	}
}

/// Run one collective step: the engine behind every adapter's `step`.
pub fn run<S: ?Sized, U, E>(
	context: &StepContext<'_>,
	operation: Operation,
	touches: &[Sequence],
	admission: impl for<'s> FnOnce(&mut Step<'s, S>) -> Result<Committed<'s, U>, E>,
) -> Result<U, E>
where
	E: From<Rejection> + Display,
{
	let mut step = Step {
		engine: Engine::open(context, operation, touches),
		_scope: PhantomData,
		_brand: PhantomData,
	};
	let result = admission(&mut step).map(|committed| committed.value);
	step.engine.finish(result)
}
