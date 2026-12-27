//! Private structural encoding for portable routine programs.
mod angle;
mod io;
#[cfg(test)]
mod tests;

use crate::semantic::SemanticError as Error;
use io::{Reader, Writer};
type Result<T> = std::result::Result<T, Error>;
