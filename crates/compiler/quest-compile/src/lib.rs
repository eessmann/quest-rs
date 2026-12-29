#![feature(allocator_ext)] // Report failure to allocate a shared gate decomposition.
#![forbid(unsafe_code)]
//! Native-independent circuits with owned identifiers and consuming compiler stages.
//!
//! Matrix target zero is the least-significant local basis bit. Targets retain
//! their supplied order; fusion explicitly maps any embedded controls. Exact algebra
//! preserves ideal global phase, but does not promise bit-identical simulation.
//!
//! ```
//! use quest_compile::{Angle, Gate, QuantumRegionBuilder};
//! let mut builder = QuantumRegionBuilder::new(1, 0)?;
//! let theta = builder.parameter("theta")?;
//! builder.gate(Gate::Rx(Angle::parameter(theta)?), &[builder.qubit(0)?], &[])?;
//! let plan = builder.finish()?.bind(&[(theta, 0.25)])?.plan()?;
//! assert_eq!(plan.instructions().len(), 1);
//! # Ok::<(), quest_compile::Error>(())
//! ```

mod beam;
mod builder;
pub mod classical;
mod diagnostics;
pub mod dispatch_recipe;
#[cfg(any(feature = "workers", feature = "synthesis"))]
mod generator;
#[cfg(feature = "macros")]
mod invocation;
mod optimize;
mod optimizer_contracts;
mod oracle;
mod pipeline;
mod structured;
#[cfg(any(feature = "workers", feature = "synthesis"))]
mod workers;

#[cfg(feature = "workers")]
pub use beam::{
	BeamCertificate, BeamMitmStatus, BeamWorkerDisposition, BeamWorkerFamily, BeamWorkerTraceEntry,
	approx::*, mitm::*,
};
pub use beam::{BeamOptions, BeamReport};
pub use builder::{AngleCapture, CapturedAngle, ProgramBuilder, capture_angle};
pub use diagnostics::{CompilerError, LanguageError};
#[cfg(any(feature = "workers", feature = "synthesis"))]
pub use generator::*;
pub use optimize::{
	AffinePhaseOperation, BoundParityPasses, Cnot, ExactOptions, ExactPasses, FusedRegion,
	FusionOptions, FusionStatus, LinearCandidateStrategy, LinearOptions, LinearPasses,
	LinearReport, LinearRewrite, LinearSynthesis, LogicalChange, LogicalEstimate, NumericalPasses,
	OptimizationReport, ParityOptions, ParityPasses, ParityReport, ParitySynthesis, Rewrite,
	RewriteKind, SimulatorProfile, TerminalOptions, TerminalReport, TerminalStatus, fold_parity,
	fold_parity_candidate, synthesize_cnot,
};
pub use optimizer_contracts::*;
pub use oracle::OracleExport;
pub use pipeline::*;
pub use structured::*;
#[cfg(feature = "workers")]
pub use workers::ZxPasses;
#[cfg(any(feature = "workers", feature = "synthesis"))]
pub use workers::{
	ExactRegionCertificate, RotationCertificate, RotationSynthesisPasses, SkippedCandidate,
	SynthesisReport, WorkerError, ZxReport,
};

pub use quest_language::angle::{Angle, BoundAngleTarget, ParameterId};
pub use quest_language::matrix::{
	KrausChannel, MatrixPolicy, NumericalOperator, UnitaryAdmission, UnitaryEvidence,
};
pub use quest_language::payload::QuantumPayload;
pub use quest_language::quantum::{
	Error, NeedsOracleTolerance, OracleBuilder, OracleFragment, OracleTolerance, Result,
};
pub use quest_language::semantic::builder::{
	Array, ArrayFunction, ArrayRef, ArraySubroutine, Bit, Bool, Expr, Float, Function,
	GateDefinition, Int, Local, Modifier, Procedure, Qubit, QubitArrayParameter, QubitParameter,
	RankedArray, RankedArrayRef, Signature, Subroutine, Uint, ValueParameter,
};
pub use quest_language::{Effectful, Numerical, Routine, Unitary};

pub use quest_language::quantum::provenance::{
	ExpansionLimits, ProvenanceGraph, ProvenanceId, ProvenanceNode,
};

pub use quest_language as language;
pub use quest_language::qasm;
pub use quest_language::quantum::evidence::EvidenceLocation;
pub use quest_language::quantum::model::*;
pub use quest_language::quantum::program::*;
pub use quest_language::rational::RBig;

#[cfg(any(feature = "workers", feature = "synthesis"))]
pub use quest_math as certified;
#[cfg(feature = "workers")]
pub mod optimizer;

/// Compiler extension traits for shared semantic regions.
pub mod prelude {
	#[cfg(any(feature = "workers", feature = "synthesis"))]
	pub use crate::RotationSynthesisPasses;
	#[cfg(feature = "workers")]
	pub use crate::{ApproximateBeamPasses, MeetInTheMiddlePasses, ZxPasses};
	pub use crate::{
		BoundParityPasses, BoundRegionExt, ExactPasses, LinearPasses, NumericalPasses,
		OracleExport, ParityPasses, PortableOptimize, PortablePass, PortablePassExt,
		TargetOptimize,
	};
}

extern crate self as quest_compile;
#[cfg(feature = "macros")]
pub use quest_macros::{circuit, circuit_file};

#[doc(hidden)]
pub mod __macro_support {
	pub use crate::builder::capture_angle;
	pub use crate::diagnostics::LanguageError;
	#[cfg(feature = "macros")]
	pub use crate::invocation::{Arguments, Invocation, Template};
	pub use crate::structured::{Constructed, MacroLocation, Program};
	pub use quest_language::quantum::OracleFragment;
	pub use quest_language::semantic::template::load as load_template;
	pub use quest_language::semantic::{CompileLimits, SemanticError, TypedModule};
	pub use quest_language::syntax::{Token, TokenKind};
	pub use quest_language::{SourceId, SourceMap, SourceSnapshot, SourceSpan};
	#[cfg(feature = "macros")]
	pub use quest_macros::__quest_invoke as invoke;
}
