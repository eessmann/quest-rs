//! Scoped semantic admission and typed lowering into executable SSA.

mod allocation;
pub mod builder;
#[doc(hidden)]
pub mod cfg;
mod compile;
mod error;
mod expressions;
pub mod finite;
mod linear;
mod module;
mod preflight;
#[doc(hidden)]
pub mod promote;
pub(crate) mod retained;
mod statements;
#[cfg(feature = "templates")]
pub mod template;
mod types;

pub use error::{CompileLimits, ErrorKind, SemanticError};
pub use module::{TypedModule, admit};
pub(crate) use types::{binary_type, place_type, storage_size};

/// Shared by compiled artifacts and the checked templates embedded by circuit macros.
#[cfg(feature = "templates")]
#[doc(hidden)]
pub const STORAGE_VERSION: u32 = 6;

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
