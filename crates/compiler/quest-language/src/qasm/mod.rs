//! Explicit-source `OpenQASM` 3.1 import and canonical structured export.
#![doc = include_str!("README.md")]
mod export;
pub use export::{ExportLimits, export_syntax};
pub type Result<T> = std::result::Result<T, Box<crate::Diagnostic>>;
fn failure(
	stage: crate::Stage,
	cause: crate::DiagnosticCause,
	message: impl Into<String>,
) -> Box<crate::Diagnostic> {
	Box::new(crate::Diagnostic::new(stage, cause, message))
}
mod resolve;
pub use resolve::{ImportLimits, IncludeEdge, IncludeResolver, ParsedModule, ResolveError, parse};
mod stdlib;
pub use resolve::NoIncludes;
pub use stdlib::{STANDARD_GATES, StandardLibrary, UPSTREAM_COMMIT, UPSTREAM_STANDARD_GATES};
mod admit;
#[cfg(feature = "templates")]
#[doc(hidden)]
pub use admit::admit_template;
pub use admit::{ImportedModule, admit_expanded, export, export_typed, import};

mod registry;
