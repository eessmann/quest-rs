//! Private structural encoding for portable routine programs.
mod angle;
mod captures;
mod io;
mod payloads;
mod scalar;
#[cfg(test)]
mod tests;

use crate::semantic::SemanticError as Error;
pub use io::{Reader, Writer};
type Result<T> = std::result::Result<T, Error>;
