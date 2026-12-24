//! Immutable, caller-identified source snapshots and checked byte spans.

mod error;
mod map;
mod snapshot;

pub use error::SourceError;
pub use map::SourceMap;
pub use snapshot::{SourceId, SourceSnapshot, SourceSpan};
