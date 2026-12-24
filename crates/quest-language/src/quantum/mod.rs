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
pub use storage::RetainedStorage;
