//! Closure-scoped collective step interface, commit point token and common inputs.
#![cfg_attr(
	not(all(feature = "mpi", quest_native_mpi)),
	expect(
		dead_code,
		reason = "the frame and the exchange belong to the MPI adapter"
	)
)]
mod engine;
#[cfg(all(feature = "mpi", quest_native_mpi))]
mod frame;

pub use engine::{StepContext, Transport, abort_job};
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub use engine::{innermost, log_abort};
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub use frame::FRAME_WORDS;

use super::{Operation, Rejection, Sequence};
use engine::{Engine, Kind};
use sha2::{Digest, Sha256};
use std::{cell::Cell, fmt::Display, io, marker::PhantomData};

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
		self.engine.transport().rank()
	}
	/// The communicator's size. Known without communicating, so asking cannot hang.
	#[must_use]
	pub const fn ranks(&self) -> usize {
		self.engine.transport().ranks()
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
		self.engine
			.set_pending_maximum(u64::try_from(local).unwrap_or(u64::MAX));
		self.engine.agree(Ok(()), Kind::Intermediate)?;
		Ok(usize::try_from(self.engine.reduced_maximum()).unwrap_or(usize::MAX))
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
			transport: self.engine.transport(),
			operation: self.engine.operation(),
			sequence: self.engine.sequence(),
			_scope: PhantomData,
			_brand: PhantomData,
		};
		match effect(admitted, &mut token) {
			Ok(value) => Ok(Committed {
				value,
				_brand: PhantomData,
			}),
			Err(error) if self.engine.transport().is_identity() => Err(error),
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
