//! ADR-0008: the execution-context seam, and the identity adapter on `Environment`.
use super::{
	Committed, NodePlacement, Operation, Rejection, Sequence, Step, StepContext, Transport, step,
};
use crate::{Environment, Register, StateVector};
use std::{fmt::Display, marker::PhantomData};

pub mod sealed {
	use super::{NodePlacement, Sequence};

	/// What a body written once needs from the context besides its steps.
	pub trait Native {
		/// The ledger every owner on this context charges.
		fn resources(&self) -> &crate::environment::RuntimeResources;
		fn placement(&self) -> NodePlacement;
	}
	/// Native access to a context's register, inside a native effect only, and what
	/// admission reads of it, including state availability, shape, deployment
	/// and the step that allocated it, if a step did.
	pub trait NativeRegister<'r> {
		fn native(&mut self) -> &mut crate::Register<'r, crate::StateVector>;
		fn require_determinate(&self) -> crate::Result<()>;
		/// Guard a committed run that needs the context's full register.
		fn run_admitted<T, E: From<crate::Error>>(
			&mut self,
			run: impl FnOnce(&mut Self) -> Result<T, E>,
		) -> Result<T, E>;
		fn shape(&self) -> crate::preparation::RegisterShape<'r>;
		fn deployment(&self) -> crate::RegisterDeployment;
		fn identity(&self) -> Option<Sequence>;
	}
}

/// Where a body runs: a plain `Environment` on one process, or a
/// `CollectiveEnvironment` over MPI. Sealed: only `quest` implements it.
pub trait ExecutionContext: sealed::Native {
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

impl sealed::Native for Environment {
	fn resources(&self) -> &crate::environment::RuntimeResources {
		&self.resources
	}
	/// One process on its own node, bounded by its memory budget alone.
	fn placement(&self) -> NodePlacement {
		NodePlacement::default()
	}
}
impl<'r> sealed::NativeRegister<'r> for Register<'r, StateVector> {
	fn native(&mut self) -> &mut Self {
		self
	}
	fn require_determinate(&self) -> crate::Result<()> {
		self.require_determinate()
	}
	fn run_admitted<T, E: From<crate::Error>>(
		&mut self,
		run: impl FnOnce(&mut Self) -> Result<T, E>,
	) -> Result<T, E> {
		self.run_admitted(run)
	}
	fn shape(&self) -> crate::preparation::RegisterShape<'r> {
		crate::preparation::RegisterShape::of(self)
	}
	fn deployment(&self) -> crate::RegisterDeployment {
		self.deployment()
	}
	fn identity(&self) -> Option<Sequence> {
		None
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
