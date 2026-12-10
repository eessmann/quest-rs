//! PROTOTYPE shape B: type-state session.
//!
//! `begin` returns an open `Session`; `agree*` end phases; `admit` consumes it at
//! the last agreement and returns `Admitted`, whose only method runs the native
//! effect. Call sites read as straight-line code. The price is that the protocol's
//! epilogue lives in destructors:
//! - dropping an open `Session` (any `?`) casts the "no" vote;
//! - dropping `Admitted` before `effect` aborts the job;
//! - `mem::forget`, `Box::leak` or an `Rc` cycle skips both, which is safe Rust.
use crate::protocol::{Engine, Rejection, Sequence};
use crate::sim::{Comm, Kind, Operation};
use std::fmt::Display;

#[must_use = "dropping an open session votes \"no\" for this rank"]
pub struct Session<'c> {
	engine: Option<Engine<'c>>,
}

#[must_use = "dropping an admitted session after the commit point aborts the job"]
pub struct Admitted<'c, A> {
	engine: Option<Engine<'c>>,
	value: Option<A>,
}

impl Comm {
	pub fn begin(&self, operation: Operation, touches: &[Sequence]) -> Session<'_> {
		Session {
			engine: Some(Engine::open(self, operation, touches)),
		}
	}
}

impl<'c> Session<'c> {
	fn engine(&mut self) -> &mut Engine<'c> {
		self.engine.as_mut().expect("open session")
	}
	#[must_use]
	pub fn ranks(&self) -> usize {
		self.engine.as_ref().expect("open session").comm.ranks()
	}
	pub fn require_equal(&mut self, bytes: &[u8]) {
		self.engine().require_equal(bytes);
	}
	/// End a phase.
	///
	/// # Errors
	/// This rank's own `Err`, or a rejection from a peer.
	pub fn agree<T, E: From<Rejection>>(&mut self, local: Result<T, E>) -> Result<T, E> {
		self.engine().agree(local, Kind::Intermediate)
	}
	/// End a phase and reduce `local` to its maximum over every rank.
	///
	/// # Errors
	/// A rejection from a peer.
	pub fn agree_max(&mut self, local: usize) -> Result<usize, Rejection> {
		let engine = self.engine();
		engine.contribute_max(local as u64);
		engine.agree(Ok(()), Kind::Intermediate)?;
		Ok(engine.reduced_max as usize)
	}
	/// The last agreement. `Ok` means every rank is past the commit point.
	///
	/// # Errors
	/// A rejection at the last agreement.
	pub fn admit<A>(mut self, admitted: A) -> Result<Admitted<'c, A>, Rejection> {
		let mut engine = self.engine.take().expect("open session");
		engine.commit_point::<Rejection>()?;
		Ok(Admitted {
			engine: Some(engine),
			value: Some(admitted),
		})
	}
}

impl Drop for Session<'_> {
	fn drop(&mut self) {
		if let Some(engine) = &mut self.engine {
			engine.leave();
		}
	}
}

impl<A> Admitted<'_, A> {
	/// Run the native effect. An `Err` aborts the job.
	pub fn effect<U, E: Display>(mut self, effect: impl FnOnce(A, Sequence) -> Result<U, E>) -> U {
		let mut engine = self.engine.take().expect("admitted session");
		let value = self.value.take().expect("admitted value");
		engine.effect(value, effect)
	}
}

impl<A> Drop for Admitted<'_, A> {
	fn drop(&mut self) {
		if let Some(engine) = &self.engine {
			engine.comm.abort(
				engine.op,
				engine.seq,
				"admitted session dropped before its native effect",
			);
		}
	}
}
