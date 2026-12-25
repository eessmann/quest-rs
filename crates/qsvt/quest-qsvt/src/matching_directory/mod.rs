//! The matching gate stream, generated from a local matching directory.
//!
//! A directory answers record lookups and marks each cycle's leader, so the one
//! generator walks every cycle once and stores nothing. Admission checks every
//! claim the stream relies on before any gate is emitted (ADR-0015).
mod directory;
mod shard;
mod stream;

pub use directory::{MatchingDirectory, OrderedRecord, ReplayLimits, ReplayStatistics};
pub use shard::ShardDirectory;
pub(crate) use stream::{admit, visit};
