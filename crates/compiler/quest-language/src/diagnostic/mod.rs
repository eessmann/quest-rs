//! Owned diagnostics suitable for frontend, verifier, and runtime boundaries.

mod cause;
mod model;
mod provenance;
#[cfg(feature = "codespan-reporting")]
mod render;

pub use cause::{DiagnosticCause, LanguageFailureKind};
pub use model::{Diagnostic, DiagnosticCode, ResourceKind, ResourceUsage, Severity, Stage};
pub use provenance::{
	Entity, ExecutionContext, InstructionOccurrence, IrOccurrence, Label, LabelStyle, Provenance,
	Replacement, Suggestion, TraceFrame, TraceKind,
};
#[cfg(feature = "codespan-reporting")]
pub use render::{RenderError, render_plain};
