//! Idiomatic, environment-bound `QuEST` 4.3 simulation.
//!
//! The pure circuit model is re-exported from [`quest_compile`]. Numerical
//! operators are immutable faer matrices; `QuEST` owns simulation storage.
#![forbid(unsafe_code)]
#![cfg_attr(
	not(all(feature = "mpi", quest_native_mpi)),
	doc = "The collective API requires both the optional MPI feature and native MPI/SUBCOMM support.
```compile_fail
use quest::collective::CollectiveEnvironment;
```"
)]
#![doc = include_str!("../README.md")]
pub mod collective;
#[cfg_attr(
	not(any(test, feature = "qsvt", all(feature = "mpi", quest_native_mpi))),
	expect(dead_code, reason = "only coherent owners admit a whole plan")
)]
mod collective_admission;
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
mod collective_payload;
mod environment;
mod error;
mod execution;
pub mod native_admission;
mod output_storage;
mod preparation;
#[cfg(feature = "qsvt")]
pub mod qsvt;
mod register;
mod structured_execution;
mod values;
pub use quest_compile::language::vm::{ClassicalValue, InterpreterLimits, RunInputs, RunOutput};
pub use structured_execution::{PreparedProgram, SampleResult};

pub use environment::{
	Capabilities, Environment, EnvironmentBuilder, EnvironmentView, ExecutionMode,
};
pub use error::{Error, Result, StructuredExecutionError};
pub use faer;
pub use num_complex::Complex64;
pub use quest_compile::*;
pub use register::{DensityMatrix, Register, RegisterDeployment, RegisterKind, StateVector};
pub use values::{MemoryBudget, Outcome, Probability, QubitCount, Shots};

#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod distributed_constraints;
