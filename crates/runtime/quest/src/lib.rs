//! Idiomatic, environment-bound `QuEST` 4.3 simulation.
//!
//! Everyday circuit construction, optimizer, standalone pass and execution
//! types are deliberately re-exported from [`quest_compile`]. Specialist
//! compiler modules (`quest_compile::language`, `quest_compile::qasm`,
//! `quest_compile::classical`, `quest_compile::dispatch_recipe`, AST/SSA and
//! artifact internals) live in `quest-compile`. Numerical operators are
//! immutable faer matrices; `QuEST` owns simulation storage.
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
#[cfg(all(feature = "mpi", quest_native_mpi))]
mod distributed;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod distributed_constraints;
mod environment;
mod error;
mod execution;
pub mod native_admission;
mod output_storage;
pub mod preparation;
#[cfg(feature = "qsvt")]
pub mod qsvt;
mod register;
#[cfg(all(test, feature = "mpi", quest_native_mpi))]
#[path = "../tests/support/routine_calls/mod.rs"]
mod routine_calls;
mod values;

pub use environment::{
	Capabilities, Environment, EnvironmentBuilder, EnvironmentView, ExecutionMode,
};
pub use error::{Error, Result, StructuredExecutionError};
pub use execution::{Preparable, PreparedProgram, SampleResult};
pub use faer;
pub use num_complex::Complex64;
pub use preparation::PreparationReport;
pub use register::{DensityMatrix, Register, RegisterDeployment, RegisterKind, StateVector};
pub use values::{MemoryBudget, Outcome, Probability, QubitCount, Shots};

#[doc(hidden)]
pub use quest_compile::__macro_support;
pub use quest_compile::language::vm::{ClassicalValue, InterpreterLimits, RunInputs, RunOutput};
pub use quest_compile::{
	Angle, ApproximationMode, BeamOptions, BeamReport, BoundParityPasses, BoundRegion,
	BoundRegionExt, BudgetLedger, CompilerError, Constructed, Control, ControlState, CostLabel,
	CostProfile, DeploymentKind, DeploymentSnapshot, ExactOptions, ExactPass, ExactPasses,
	Executable, FusedRegion, FusionOptions, FusionStatus, Gate, KrausChannel, LanguageError,
	LinearOptions, LinearPass, LinearPasses, MatrixPolicy, NativeWeights, NumericalOperator,
	NumericalPasses, OptimizationLimits, OptimizationTarget, OptimizerSnapshot, OracleBuilder,
	OracleExport, OracleFragment, ParameterId, ParityOptions, ParityPass, ParityPasses, PassClaim,
	PassOutput, PipelineReport, PortableClaimKind, PortableObjective, PortableOptimize,
	PortableOptimizer, PortableOptions, PortableOutcome, PortablePass, PortablePassExt,
	PortableProvenance, PortableScopedClaim, PortableScore, PortableSearchReport, PortableStage,
	Program, ProgramBuilder, QuantumRegion, QuantumRegionBuilder, RBig, RegionPipeline, RegionPlan,
	RegionStep, RotationSynthesisPasses, ScopedClaim, SimulatorProfile, StageError, Staged,
	StopReason, StructuredPipeline, StructuredQuantumOptions, StructuredStep, SynthesisReport,
	TargetForecast, TargetOptimizationReport, TargetOptimize, TargetOptimizer, TargetOptions,
	TargetProgram, TargetRegion, TargetSkippedStage, TargetSnapshotId, TerminalOptions,
	TerminalReport, TerminalStatus, Verified, VerifiedFusionOrder, WorkerError, certified, circuit,
	circuit_file, prelude,
};
#[cfg(feature = "workers")]
pub use quest_compile::{
	ApproximateBeamPasses, BeamCertificate, BeamMitmStatus, BeamWorkerDisposition,
	BeamWorkerFamily, BeamWorkerTraceEntry, MeetInTheMiddlePasses, ZxPasses, ZxReport, optimizer,
};
pub use quest_compile::{Effectful, Numerical, Routine, Unitary};
