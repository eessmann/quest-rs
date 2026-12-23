//! The matching gate stream, generated from a local matching directory.
//!
//! A directory answers record lookups and marks each cycle's leader, so the one
//! generator walks every cycle once and stores nothing. Admission checks every
//! claim the stream relies on before any gate is emitted (ADR-0015).
use crate::{Error, FrozenMatchingRecord, MatchingHeader, Result};

mod shard;
mod stream;
pub use shard::ShardDirectory;
pub(crate) use stream::{admit, visit};

/// One record in a directory's source order, and whether its source is the
/// smallest in its cycle of the colour's completed permutation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrderedRecord {
	pub record: FrozenMatchingRecord,
	pub leads_cycle: bool,
}
/// The frozen matching records of one matching encoding, looked up by source,
/// by destination and in source order.
///
/// A directory is immutable: every answer stays the same for its whole
/// lifetime. The trait is open because [`crate::MatchingEncoding::new`] checks
/// the answers against each other and against the header.
pub trait MatchingDirectory: std::fmt::Debug {
	fn header(&self) -> MatchingHeader;
	/// # Errors
	/// Rejects retained allocation accounting overflow.
	fn retained_bytes(&self) -> Result<usize>;
	/// Conservative computational work per lookup, including local searches.
	fn query_work_bound(&self) -> usize;
	/// The first record strictly beyond the bound, in ascending or, when
	/// `reverse` is set, descending source order.
	/// # Errors
	/// Propagates the directory's own failures.
	fn next_record(
		&self,
		color: usize,
		bound: Option<usize>,
		reverse: bool,
	) -> Result<Option<OrderedRecord>>;
	/// The record of a touched column; an untouched column returns `None`.
	/// # Errors
	/// Propagates the directory's own failures.
	fn forward(&self, color: usize, source: usize) -> Result<Option<FrozenMatchingRecord>>;
	/// The source mapped to a touched destination; an untouched one returns `None`.
	/// # Errors
	/// Propagates the directory's own failures.
	fn reverse(&self, color: usize, destination: usize) -> Result<Option<usize>>;
}

/// Limits on admission and one subsequent replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayLimits {
	pub max_bytes: usize,
	pub max_queries: usize,
	pub max_work: usize,
	pub max_gates: usize,
}
impl Default for ReplayLimits {
	fn default() -> Self {
		Self {
			max_bytes: 67_108_864,
			max_queries: 16_777_216,
			max_work: 268_435_456,
			max_gates: 16_777_216,
		}
	}
}
/// Modeled cost of admission plus one replay; no measured memory or time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayStatistics {
	/// Directory lookups.
	pub queries: usize,
	/// Lookup, hashing and emission work, including admission's dry runs.
	pub work: usize,
	/// Gates one replay emits, in either orientation.
	pub gates: usize,
	pub retained_bytes: usize,
}
impl ReplayStatistics {
	const fn check(self, limits: ReplayLimits) -> Result<()> {
		if self.queries > limits.max_queries {
			return Err(Error::Budget("matching replay queries"));
		}
		if self.work > limits.max_work {
			return Err(Error::Budget("matching replay work"));
		}
		if self.gates > limits.max_gates {
			return Err(Error::Budget("matching replay gates"));
		}
		if self.retained_bytes > limits.max_bytes {
			return Err(Error::Budget("matching replay bytes"));
		}
		Ok(())
	}
	/// The cost of this stage followed by the next one.
	fn then(self, next: Self) -> Result<Self> {
		Ok(Self {
			queries: sum(self.queries, next.queries)?,
			work: sum(self.work, next.work)?,
			gates: self.gates.max(next.gates),
			retained_bytes: self.retained_bytes.max(next.retained_bytes),
		})
	}
	fn query<D: MatchingDirectory>(&mut self, directory: &D, limits: ReplayLimits) -> Result<()> {
		self.queries = sum(self.queries, 1)?;
		self.work(directory.query_work_bound().max(1), limits)
	}
	fn gate(&mut self, limits: ReplayLimits) -> Result<()> {
		self.gates = sum(self.gates, 1)?;
		self.work(1, limits)
	}
	fn work(&mut self, units: usize, limits: ReplayLimits) -> Result<()> {
		self.work = sum(self.work, units)?;
		self.check(limits)
	}
}
fn sum(a: usize, b: usize) -> Result<usize> {
	a.checked_add(b)
		.ok_or(Error::Budget("matching replay count"))
}
