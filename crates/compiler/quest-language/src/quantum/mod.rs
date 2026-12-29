//! Checked finite quantum regions and immutable semantic payloads.

mod error;
pub mod evidence;
mod gate_matrix;
pub mod model;
mod oracle;
pub mod program;
pub mod provenance;
mod storage;

pub use error::{Error, Result};
pub use model::*;
pub use oracle::*;
pub use program::*;
pub use provenance::*;
#[doc(hidden)]
pub use storage::DefinitionStorage;
pub use storage::RetainedStorage;
pub(crate) use storage::StagedStorage;
