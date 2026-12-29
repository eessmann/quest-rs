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
pub use io::{Budget, Identity, Output, Reader, Writer, bytes};
type Result<T> = std::result::Result<T, Error>;

/// A distinct file and definition namespace with no executable publication.
#[expect(
	clippy::redundant_pub_crate,
	reason = "keep the stored authority crate-private even if the enclosing module is exported"
)]
pub(crate) fn fresh_origin() -> Result<(super::SnapshotId, super::ProgramId)> {
	let owner = super::ProgramId::fresh()?;
	Ok((super::SnapshotId(owner), owner))
}
