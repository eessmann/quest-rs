//! Collective steps: the only way a collective operation agrees across ranks.
//!
//! A caller opens a step with one admission closure of plain `?` code and ends it
//! with [`Step::commit`]. Before the commit point, any rank's failure, including an
//! early return, becomes a [`Rejection`] on every rank: each rank returns an error
//! and the job continues. After the commit point, a failure is a job abort, and every
//! abort logs one line first. The step owns operation identity, sequence numbers,
//! the handshake, agreements and phases, common inputs, exchanges and teardown.
//!
//! Two adapters run the same step. A plain [`Environment`](crate::Environment) runs
//! it as the identity on a single process; under the `mpi` feature,
//! `CollectiveEnvironment` and `MpiCommunicator` run it over MPI. Code written once
//! against [`ExecutionContext`] runs on both.
//!
//! A step cannot leave its closure, so there is no handle to forget or leak:
//! ```compile_fail,E0521
//! use quest::collective::{ExecutionContext, Operation};
//! let env = quest::Environment::builder().build().unwrap();
//! let mut escaped = None;
//! let _: Result<(), quest::Error> = env.step(Operation::StateVector, &[], |step| {
//!     escaped = Some(step);
//!     Err(quest::Error::Value("escaped"))
//! });
//! ```
//! Admission cannot finish without committing or failing: only
//! [`Step::commit`] makes the token the closure must return.
//! ```compile_fail,E0308
//! use quest::collective::{ExecutionContext, Operation};
//! let env = quest::Environment::builder().build().unwrap();
//! let _: Result<(), quest::Error> = env.step(Operation::StateVector, &[], |_step| Ok(()));
//! ```
//! The same closure, ended by `commit`, compiles:
//! ```no_run
//! use quest::collective::{ExecutionContext, Operation};
//! let env = quest::Environment::builder().build().unwrap();
//! let _: Result<(), quest::Error> =
//!     env.step(Operation::StateVector, &[], |step| step.commit((), |(), _| Ok(())));
//! ```
#[cfg_attr(
	not(any(test, feature = "qsvt", all(feature = "mpi", quest_native_mpi))),
	expect(dead_code, reason = "only coherent owners admit a whole plan")
)]
pub(crate) mod admission;
mod context;
mod operation;
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub(crate) mod payload;
mod placement;
mod step;

pub use context::ExecutionContext;
/// What a body written once reads of its context and register (ADR-0008).
#[cfg(feature = "qsvt")]
pub(crate) use context::sealed::{Native, NativeRegister};
pub use operation::Operation;
pub use placement::NodePlacement;
pub use step::{Committed, CommonInput, Effect, Step};
pub(crate) use step::{StepContext, Transport};

use std::fmt;

/// A step's position in its communicator's order of steps, the same on every rank.
/// A collective resource is identified by the sequence number of the step that
/// created it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sequence(u64);
impl Sequence {
	#[must_use]
	pub const fn get(self) -> u64 {
		self.0
	}
}
impl fmt::Display for Sequence {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "#{}", self.0)
	}
}

/// Why a step was rejected on a rank whose own admission succeeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RejectionCause {
	/// Another rank's local admission failed.
	AnotherRank,
	/// A common input differs between ranks.
	CommonInputsDiffer,
}

/// The outcome of a collective step when any rank's local admission fails.
///
/// Only the fact of rejection is common to all ranks: the failing rank keeps its own
/// error, and its peers receive this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
	operation: Operation,
	sequence: Sequence,
	cause: RejectionCause,
}
impl Rejection {
	#[must_use]
	pub const fn operation(&self) -> Operation {
		self.operation
	}
	#[must_use]
	pub const fn sequence(&self) -> Sequence {
		self.sequence
	}
	#[must_use]
	pub const fn cause(&self) -> RejectionCause {
		self.cause
	}
}
impl fmt::Display for Rejection {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self.cause {
			RejectionCause::AnotherRank => write!(
				f,
				"another rank rejected {:?} step {}",
				self.operation, self.sequence
			),
			RejectionCause::CommonInputsDiffer => write!(
				f,
				"{:?} step {} was rejected: common inputs differ between ranks",
				self.operation, self.sequence
			),
		}
	}
}
impl std::error::Error for Rejection {}

#[cfg(all(feature = "mpi", quest_native_mpi))]
mod environment;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub(crate) mod mpi;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub use environment::{
	CollectiveEnvironment, CollectiveEnvironmentBuilder, CollectiveRegister, CollectiveReservation,
	PreparedCoherentProgram,
};
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub use mpi::{
	MpiCollectiveLane, MpiCommunicator, MpiMessageStatus, MpiRuntime, MpiThreadView,
	SharedMemoryTopology,
};
