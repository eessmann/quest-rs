//! Private structural encoding for portable routine programs.
mod angle;
mod bindings;
mod captures;
mod cfg;
mod coherent;
mod io;
mod payloads;
mod program;
mod records;
mod scalar;
#[cfg(test)]
mod tests;

use crate::semantic::SemanticError as Error;
pub use io::{Reader, Writer};
type Result<T> = std::result::Result<T, Error>;
