//! Owned sparse matching shards; no shard retains its source matching plan.
use crate::{
	CyclicPartition, Error, FrozenMatchingRecord, MatchingEncoding, MatchingHeader,
	NumericalPolicy, RecordCoverage, Result, matching_record::visit_records,
};

/// The frozen matching records one part of a cyclic partition owns, with
/// their matching header.
///
/// Every colour's column at an owned source belongs to the shard, including
/// completion columns. Only the header is replicated. Untouched coordinates
/// and padded colours are implicit completion columns.
#[derive(Debug, Clone)]
pub struct MatchingShard {
	header: MatchingHeader,
	partition: CyclicPartition,
	records: Vec<FrozenMatchingRecord>,
}
impl MatchingShard {
	/// Snapshot this partition from an existing plan, retaining no parent storage.
	/// This is a preprocessing convenience; distributed applications distribute
	/// these owned shards before releasing the complete source plan.
	/// # Errors
	/// Rejects malformed source metadata and storage limits.
	pub fn from_encoding(
		encoding: &MatchingEncoding,
		partition: CyclicPartition,
		policy: NumericalPolicy,
	) -> Result<Self> {
		let count = encoding
			.matchings()
			.iter()
			.map(|matching| {
				matching
					.permutation()
					.iter()
					.filter(|&&(source, _)| partition.owns(source))
					.count()
			})
			.sum();
		let bytes = storage_bytes(count)?
			.checked_add(crate::RECORD_FINGERPRINT_SCRATCH_BYTES)
			.ok_or(Error::Budget("matching hash scratch"))?;
		if bytes > policy.max_bytes {
			return Err(Error::Budget("matching shard storage"));
		}
		let header = MatchingHeader::from_encoding(encoding)?;
		let mut records = Vec::new();
		records
			.try_reserve_exact(count)
			.map_err(|_| Error::Budget("matching shard allocation"))?;
		visit_records(encoding, |record| {
			if partition.owns(record.column().source) {
				records.push(record);
			}
			Ok(())
		})?;
		Self::from_parts(header, partition, records, policy)
	}
	/// Admit records this part owns: header ranges, ownership, duplicates and
	/// counts. A single part also checks its coverage against the header;
	/// global coverage and permutation closure across several parts must be
	/// admitted by the collective runtime before any native mutation.
	/// # Errors
	/// Rejects an invalid header, foreign or out-of-range records, duplicates,
	/// a coverage mismatch and budgets.
	pub fn from_parts(
		header: MatchingHeader,
		partition: CyclicPartition,
		mut records: Vec<FrozenMatchingRecord>,
		policy: NumericalPolicy,
	) -> Result<Self> {
		header.validate()?;
		let whole = partition.count() == 1;
		let peak = storage_bytes(records.capacity())?
			.checked_add(if whole {
				crate::RECORD_FINGERPRINT_SCRATCH_BYTES
			} else {
				0
			})
			.ok_or(Error::Budget("matching hash scratch"))?;
		if peak > policy.max_bytes {
			return Err(Error::Budget("matching shard storage"));
		}
		for record in &records {
			record.check_domain(header)?;
			if !partition.owns(record.column().source) {
				return Err(Error::Encoding("matching record outside shard ownership"));
			}
		}
		records.sort_unstable_by_key(key);
		if records
			.windows(2)
			.any(|pair| matches!(pair, [a, b] if key(a) == key(b)))
		{
			return Err(Error::Encoding("duplicate matching shard column"));
		}
		if records.len() > header.record_count {
			return Err(Error::Encoding("matching payload differs from manifest"));
		}
		let shard = Self {
			header,
			partition,
			records,
		};
		if whole {
			shard.coverage()?.check(header)?;
		}
		Ok(shard)
	}
	#[must_use]
	pub const fn header(&self) -> MatchingHeader {
		self.header
	}
	#[must_use]
	pub const fn partition(&self) -> CyclicPartition {
		self.partition
	}
	/// Owned records sorted by colour, then source.
	#[must_use]
	pub fn records(&self) -> &[FrozenMatchingRecord] {
		&self.records
	}
	/// Coverage of the owned records, for collective payload admission.
	/// # Errors
	/// Rejects unrepresentable record words.
	pub fn coverage(&self) -> Result<RecordCoverage> {
		let mut coverage = RecordCoverage::default();
		for record in &self.records {
			coverage.add(record)?;
		}
		Ok(coverage)
	}
	/// # Errors
	/// Rejects byte-accounting overflow.
	pub fn storage_bytes(&self) -> Result<usize> {
		storage_bytes(self.records.capacity())
	}
	/// This part's record for a column, or its completion column if untouched.
	/// # Errors
	/// Rejects indices outside the header or owned by a different part.
	pub fn record(&self, color: usize, source: usize) -> Result<FrozenMatchingRecord> {
		if color >= self.header.num_colors
			|| source >= self.header.system_dimension()?
			|| !self.partition.owns(source)
		{
			return Err(Error::Encoding("matching column outside shard ownership"));
		}
		Ok(self
			.records
			.binary_search_by_key(&(color, source), key)
			.ok()
			.and_then(|index| self.records.get(index))
			.copied()
			.unwrap_or_else(|| FrozenMatchingRecord::completion(color, source, source)))
	}
}
const fn key(record: &FrozenMatchingRecord) -> (usize, usize) {
	let column = record.column();
	(column.color, column.source)
}
fn storage_bytes(count: usize) -> Result<usize> {
	count
		.checked_mul(size_of::<FrozenMatchingRecord>())
		.and_then(|n| n.checked_add(size_of::<MatchingShard>()))
		.ok_or(Error::Budget("matching shard bytes"))
}
