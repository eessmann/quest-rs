//! Scoped semantic admission and typed lowering into executable SSA.

mod allocation;
pub mod builder;
#[doc(hidden)]
pub mod cfg;
mod compile;
mod error;
mod expressions;
pub mod finite;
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
