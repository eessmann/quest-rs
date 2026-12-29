//! Native-independent language semantics, immutable sources, and owned diagnostics.
#![forbid(unsafe_code)]

/// Exact mathematical angle semantics shared by every frontend.
pub mod angle;
/// Checked fixed-width classical values.
pub mod classical;
/// Owned diagnostics and optional plain-text rendering.
pub mod diagnostic;
/// Project-owned gate registry and phase-exact algebraic definitions.
pub mod gates;
/// Immutable matrix storage and numerical admission.
pub mod matrix;
/// Exact Pauli strings and sums.
pub mod pauli;
/// Immutable quantum effect payloads retained in checked programs.
pub mod payload;
/// Explicit-source `OpenQASM` 3.1 import and canonical structured export.
pub mod qasm;
/// Shared finite-region semantics and checked capability data.
pub mod quantum;
/// Project-wide exact rational storage and checked conversion.
pub mod rational;
/// Shared, typed routine handles.
pub mod routine;
/// Typed structured semantic admission.
pub mod semantic;
/// Immutable, caller-identified source snapshots and checked byte spans.
pub mod source;
/// Independently verified classical SSA and quantum effects.
pub mod ssa;
/// Quest-owned exact angle obligations around the audited affine engine.
pub mod symbolic;
/// Shared frontend grammar and source/token adapters.
pub mod syntax;
/// Bounded interpreter for independently verified SSA.
pub mod vm;

pub use angle::{Angle, BoundAngleTarget, ParameterId};
pub use diagnostic::{Diagnostic, DiagnosticCause, DiagnosticCode, Stage};
pub use gates::GateKind;
pub use matrix::{KrausChannel, MatrixPolicy, NumericalOperator};
pub use payload::QuantumPayload;
pub use routine::{Effectful, Numerical, Routine, Unitary};
pub use source::{SourceError, SourceId, SourceMap, SourceSnapshot, SourceSpan};
