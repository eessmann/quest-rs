//! Prepared QSVT execution with explicit projection and consuming conditioning.
//!
//! Preparation freezes binary64 native resources. It performs no certification
//! or multiprecision calculation. Bounds on the mathematical transform remain
//! separate from floating point execution observations.
//!
//! A result exclusively borrows its register. Copying its mass observations
//! cannot authorize conditioning after the register has been released.
//!
//! Rejection leaves the register untouched. On a single process, a failed
//! run after the commit point leaves it indeterminate. Reads and further runs
//! require successful initialization or [explicit acceptance](crate::Register::accept_indeterminate_state).
//! Under MPI a failure after the commit point aborts the job.
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod amplitude_preparation;
mod continuation;
mod error;
mod hadamard;
pub mod matching;
pub mod matching_lcu;
mod payload;
#[cfg(all(feature = "qsvt-io", quest_native_mpi))]
pub mod persisted_matching;
mod projection;
pub mod replay_native;
mod reporting;
pub mod source_transform;
mod stages;
mod transform;

pub use error::{Error, Result, Stage};
pub use hadamard::{OverlapBuilder, OverlapObservation, PreparedOverlap};
pub use quest_qsvt as model;
pub use reporting::NativeDispatchReport;
pub use transform::{
	ConditionedResult, ExecutionResult, MassObservation, MissingTransform, PreparationBuilder,
	PreparedTransform, SuppliedTransform,
};
use transform::{at, physical_bit};
