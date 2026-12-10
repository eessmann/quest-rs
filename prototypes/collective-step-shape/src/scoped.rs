//! PROTOTYPE shape A: closure-scoped step, after `std::thread::scope`.
//!
//! The step runs the caller's admission closure and owns the epilogue. Phases end
//! in `agree*` calls inside the closure. `commit` joins the last agreement to the
//! native effect, and is the only way to make the `Committed` token the closure
//! must return. So:
//! - an early `?` anywhere in admission returns from the closure, and the step casts
//!   that rank's "no" vote into whichever agreement its peers are waiting in;
//! - no caller code runs between the last agreement and the native effect;
//! - there is no handle to leak, forget or hold across a `?`.
use crate::protocol::{Engine, Rejection, Sequence, State};
use crate::sim::{Comm, Kind, Operation};
use std::cell::Cell;
use std::fmt::Display;
use std::marker::PhantomData;

pub struct Step<'s> {
	engine: Engine<'s>,
	_brand: PhantomData<Cell<&'s ()>>,
}

/// Proof that this step passed its commit point and ran its native effect.
#[must_use]
pub struct Committed<'s, U> {
	value: U,
	_brand: PhantomData<Cell<&'s ()>>,
}

impl Comm {
	/// Run one collective step. `Err` only ever means a rejection on every rank.
	///
	/// # Errors
	/// This rank's own admission error, or `E::from(Rejection)` on its peers.
	pub fn step<U, E>(
		&self,
		operation: Operation,
		touches: &[Sequence],
		admission: impl for<'s> FnOnce(&mut Step<'s>) -> Result<Committed<'s, U>, E>,
	) -> Result<U, E>
	where
		E: From<Rejection> + Display,
	{
		let mut step = Step {
			engine: Engine::open(self, operation, touches),
			_brand: PhantomData,
		};
		let result = admission(&mut step).map(|c| c.value);
		let engine = &mut step.engine;
		match (engine.state, result) {
			(State::Committed, Ok(value)) => Ok(value),
			(State::Committed, Err(e)) => engine.comm.abort(
				engine.op,
				engine.seq,
				format!("failure after the commit point: {e}"),
			),
			(State::Rejected(_), result) => result,
			(State::Open, Err(e)) => {
				// Issue #2: an early return is this rank's "no" vote.
				engine.leave();
				Err(e)
			}
			(State::Open, Ok(_)) => unreachable!("Committed is only made by commit"),
		}
	}
}

impl<'s> Step<'s> {
	#[must_use]
	pub fn rank(&self) -> usize {
		self.engine.comm.rank
	}
	/// Known without communicating, so admission never needs a fallible `size()`.
	#[must_use]
	pub fn ranks(&self) -> usize {
		self.engine.comm.ranks()
	}
	#[must_use]
	pub const fn sequence(&self) -> Sequence {
		Sequence(self.engine.seq)
	}
	/// These bytes must be equal on every rank; compared as a digest at the next agreement.
	pub fn require_equal(&mut self, bytes: &[u8]) {
		self.engine.require_equal(bytes);
	}
	/// End a phase.
	///
	/// # Errors
	/// This rank's own `Err`, or a rejection from a peer.
	pub fn agree<T, E: From<Rejection>>(&mut self, local: Result<T, E>) -> Result<T, E> {
		self.engine.agree(local, Kind::Intermediate)
	}
	/// End a phase, and get the maximum of `local` over every rank from the same reduction.
	///
	/// # Errors
	/// A rejection from a peer.
	pub fn agree_max(&mut self, local: usize) -> Result<usize, Rejection> {
		self.engine.contribute_max(local as u64);
		self.engine.agree(Ok(()), Kind::Intermediate)?;
		Ok(self.engine.reduced_max as usize)
	}
	/// The last agreement, then the commit point, then `effect`. An `Err` from
	/// `effect` aborts the job.
	///
	/// # Errors
	/// A rejection at the last agreement.
	pub fn commit<A, U, E>(
		&mut self,
		admitted: A,
		effect: impl FnOnce(A, Sequence) -> Result<U, E>,
	) -> Result<Committed<'s, U>, E>
	where
		E: From<Rejection> + Display,
	{
		self.engine.commit_point::<E>()?;
		Ok(Committed {
			value: self.engine.effect(admitted, effect),
			_brand: PhantomData,
		})
	}
}

/// Dropping a collective owner is itself a step (#5), so a rank that leaves early meets a mismatch.
pub fn teardown(comm: &Comm) {
	let done: Result<(), Rejection> =
		comm.step(Operation::Teardown, &[], |s| s.commit((), |(), _| Ok(())));
	done.unwrap_or_else(|r| comm.abort(Operation::Teardown, r.sequence, r));
}
