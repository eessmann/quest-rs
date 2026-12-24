//! Matching-based sparse block encodings, frozen records, shards, and fingerprints.
mod encoding;
mod fingerprint;
mod record;
mod shard;

pub use encoding::{MatchingEncoding, MatchingErrorMetadata};
pub(crate) use encoding::{admit, bit, reserve};
pub use fingerprint::{
	RECORD_FINGERPRINT_SCRATCH_BYTES, record_fingerprint, record_fingerprint_work,
};
pub use record::{
	CyclicPartition, FrozenMatchingRecord, MatchingColumn, MatchingHeader, RecordCoverage,
};
pub use shard::MatchingShard;
