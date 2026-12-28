//! Scoped semantic admission and typed lowering into executable SSA.

mod allocation;
pub mod builder;
mod cfg;
mod compile;
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "source imports await linkage into caller programs"
	)
)]
mod declarations;
pub(crate) mod draft;
mod error;
mod expressions;
pub mod finite;
mod linear;
mod module;
mod preflight;
mod promote;
pub(crate) mod retained;
mod statements;
#[cfg(feature = "templates")]
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "private records until the template and artifact switch"
	)
)]
pub(crate) mod stored;
#[cfg(feature = "templates")]
pub mod template;
mod types;
mod validate;

pub use error::{CompileLimits, ErrorKind, SemanticError};
pub use module::{TypedModule, admit};
pub(crate) use types::storage_size;
use types::{binary_type, place_type};

#[cfg(test)]
pub(crate) fn lower(
	module: &crate::syntax::Module,
	limits: CompileLimits,
) -> Result<draft::Program, SemanticError> {
	// Keep the original expressions, control flow and uncombined modifiers
	// for the independent pre-promotion interpreter.
	Ok(compile::compile(module, limits)?.program)
}

/// Shared by compiled artifacts and the checked templates embedded by circuit macros.
#[cfg(feature = "templates")]
#[doc(hidden)]
pub const STORAGE_VERSION: u32 = 7;

/// Only reread the header if the current layout failed to decode. The
/// caller must check the encoded storage budget before either read.
#[cfg(feature = "templates")]
#[doc(hidden)]
#[must_use]
pub fn incompatible_storage_version(encoded: &str, decoded: Option<u32>) -> Option<u32> {
	#[derive(serde::Deserialize)]
	struct Header {
		version: u32,
	}
	decoded
		.or_else(|| {
			serde_json::from_str::<Header>(encoded)
				.ok()
				.map(|header| header.version)
		})
		.filter(|version| *version != STORAGE_VERSION)
}

/// Staged comparison with the routine interpreter for self-contained sources.
#[cfg(test)]
pub(crate) fn linked(
	syntax: &crate::syntax::Module,
	limits: CompileLimits,
) -> Result<crate::ssa::VerifiedRoutineProgram, SemanticError> {
	linked_with_captures(syntax, &crate::ssa::Captures::default(), limits)
}

#[cfg(test)]
pub(crate) fn linked_with_captures(
	syntax: &crate::syntax::Module,
	captures: &crate::ssa::Captures,
	limits: CompileLimits,
) -> Result<crate::ssa::VerifiedRoutineProgram, SemanticError> {
	Ok(
		declarations::structured(syntax, captures, &[], &[], limits)?
			.verified()
			.clone(),
	)
}
