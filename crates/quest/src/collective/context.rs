//! ADR-0008: the execution-context seam, and the identity adapter on `Environment`.
use super::{Committed, Operation, Rejection, Sequence, Step, StepContext, Transport, step};
use crate::{Environment, Register, StateVector};
use std::{fmt::Display, marker::PhantomData};

pub mod sealed {
	pub trait Sealed {}
	/// Native access to a context's register, inside a native effect only, and the
	/// shape run admission compares it by.
	pub trait NativeRegister<'r> {
		fn native(&mut self) -> &mut crate::Register<'r, crate::StateVector>;
		fn shape(&self) -> crate::preparation::RegisterShape<'r>;
	}
}

/// Where a body runs: a plain `Environment` on one process, or a
/// `CollectiveEnvironment` over MPI. Sealed: only `quest` implements it.
pub trait ExecutionContext: sealed::Sealed {
	/// The context's state-vector register.
	type Register<'r>: sealed::NativeRegister<'r>
	where
		Self: 'r;

	/// Run one collective step on this context. `Err` only ever means a rejection:
	/// this rank's own admission error, or `E::from(Rejection)` on its peers.
	///
	/// # Errors
	/// A rejection; on a single process, also the native effect's error.
	fn step<U, E>(
		&self,
		operation: Operation,
		touches: &[Sequence],
		admission: impl for<'s> FnOnce(&mut Step<'s, Self>) -> Result<Committed<'s, U>, E>,
	) -> Result<U, E>
	where
		E: From<Rejection> + Display;
}

impl sealed::Sealed for Environment {}
impl<'r> sealed::NativeRegister<'r> for Register<'r, StateVector> {
	fn native(&mut self) -> &mut Self {
		self
	}
	fn shape(&self) -> crate::preparation::RegisterShape<'r> {
		crate::preparation::RegisterShape::of(self)
	}
}

/// The identity adapter. A plain `Environment` can never be distributed, because
/// its builder rejects every distribution mode, so an identity agreement is exact.
impl ExecutionContext for Environment {
	type Register<'r> = Register<'r, StateVector>;

	fn step<U, E>(
		&self,
		operation: Operation,
		touches: &[Sequence],
		admission: impl for<'s> FnOnce(&mut Step<'s, Self>) -> Result<Committed<'s, U>, E>,
	) -> Result<U, E>
	where
		E: From<Rejection> + Display,
	{
		step::run(
			&StepContext {
				counter: &self.steps,
				transport: Transport::Identity(PhantomData),
			},
			operation,
			touches,
			admission,
		)
	}
}

impl<S: ExecutionContext + ?Sized> super::Effect<'_, S> {
	/// The native register behind a context's register. Only the native effect of a
	/// committed step can reach it.
	pub fn register<'a, 'r>(
		&self,
		register: &'a mut S::Register<'r>,
	) -> &'a mut Register<'r, StateVector>
	where
		S: 'r,
	{
		sealed::NativeRegister::native(register)
	}
}
