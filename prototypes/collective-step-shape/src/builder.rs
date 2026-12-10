//! PROTOTYPE shape C: lazy builder.
//!
//! Each phase is its own closure; the step inserts an agreement between them and
//! runs the chain only at `commit`. No caller code exists between phases, so issue
//! #2 has nowhere to live. The price:
//! - values cross phases only as closure returns (tuples of everything later
//!   phases or the effect need);
//! - every closure is alive at once, so admission and effect cannot borrow the
//!   same state shared and mutable (see `project`).
//!
//! Built on shape A's step: the protocol is the same, only the call site differs.
use crate::protocol::{Rejection, Sequence};
use crate::scoped::Step;
use crate::sim::{Comm, Operation};
use std::fmt::Display;
use std::marker::PhantomData;

/// What a phase closure may do: local facts and contributions to the agreement that ends it.
pub struct Ctx<'a, 's> {
	step: &'a mut Step<'s>,
	reduced_max: usize,
	pending: Option<usize>,
}
impl Ctx<'_, '_> {
	#[must_use]
	pub fn ranks(&self) -> usize {
		self.step.ranks()
	}
	pub fn require_equal(&mut self, bytes: &[u8]) {
		self.step.require_equal(bytes);
	}
	/// Contribute to a maximum reduced by the agreement that ends this phase.
	pub fn contribute_max(&mut self, local: usize) {
		self.pending = Some(self.pending.unwrap_or(0).max(local));
	}
	/// The maximum reduced by the agreement that ended the previous phase.
	#[must_use]
	pub const fn reduced_max(&self) -> usize {
		self.reduced_max
	}
}

pub struct StepBuilder<'c> {
	comm: &'c Comm,
	operation: Operation,
	touches: Vec<Sequence>,
}

pub struct Phases<'c, T, E, F> {
	comm: &'c Comm,
	operation: Operation,
	touches: Vec<Sequence>,
	run: F,
	_types: PhantomData<fn() -> (T, E)>,
}

impl Comm {
	#[must_use]
	pub fn step_builder(&self, operation: Operation, touches: &[Sequence]) -> StepBuilder<'_> {
		StepBuilder {
			comm: self,
			operation,
			touches: touches.to_vec(),
		}
	}
}

/// Ends a phase: the agreement, with any maximum the phase contributed.
fn boundary<T, E: From<Rejection>>(
	step: &mut Step<'_>,
	value: T,
	pending: Option<usize>,
) -> Result<(T, usize), E> {
	match pending {
		Some(max) => {
			let max = step.agree_max(max)?;
			Ok((value, max))
		}
		None => Ok((step.agree(Ok::<T, E>(value))?, 0)),
	}
}

impl<'c> StepBuilder<'c> {
	pub fn admit<T, E, F>(
		self,
		phase: F,
	) -> Phases<
		'c,
		(T, Option<usize>),
		E,
		impl for<'s> FnOnce(&mut Step<'s>) -> Result<(T, Option<usize>), E>,
	>
	where
		F: FnOnce(&mut Ctx<'_, '_>) -> Result<T, E>,
	{
		Phases {
			comm: self.comm,
			operation: self.operation,
			touches: self.touches,
			run: move |step: &mut Step<'_>| {
				let mut ctx = Ctx {
					step,
					reduced_max: 0,
					pending: None,
				};
				let value = phase(&mut ctx)?;
				Ok((value, ctx.pending))
			},
			_types: PhantomData,
		}
	}
}

impl<'c, T, E, F> Phases<'c, (T, Option<usize>), E, F>
where
	E: From<Rejection> + Display,
	F: for<'s> FnOnce(&mut Step<'s>) -> Result<(T, Option<usize>), E>,
{
	/// Add a phase. The step agrees on the previous phase before running this one.
	pub fn then<T2, G>(
		self,
		phase: G,
	) -> Phases<
		'c,
		(T2, Option<usize>),
		E,
		impl for<'s> FnOnce(&mut Step<'s>) -> Result<(T2, Option<usize>), E>,
	>
	where
		G: FnOnce(&mut Ctx<'_, '_>, T) -> Result<T2, E>,
	{
		let previous = self.run;
		Phases {
			comm: self.comm,
			operation: self.operation,
			touches: self.touches,
			run: move |step: &mut Step<'_>| {
				let (value, pending) = previous(step)?;
				let (value, reduced_max) = boundary::<T, E>(step, value, pending)?;
				let mut ctx = Ctx {
					step,
					reduced_max,
					pending: None,
				};
				let next = phase(&mut ctx, value)?;
				Ok((next, ctx.pending))
			},
			_types: PhantomData,
		}
	}

	/// Run every phase, the last agreement, then `effect`. An `Err` from `effect` aborts.
	///
	/// # Errors
	/// This rank's own admission error, or a rejection from a peer.
	pub fn commit<U>(self, effect: impl FnOnce(T, Sequence) -> Result<U, E>) -> Result<U, E> {
		let run = self.run;
		self.comm.step(self.operation, &self.touches, move |step| {
			let (value, pending) = run(step)?;
			let value = match pending {
				Some(_) => boundary::<T, E>(step, value, pending)?.0,
				None => value,
			};
			step.commit(value, effect)
		})
	}
}
