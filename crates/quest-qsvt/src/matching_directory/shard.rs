//! The standard in-memory matching directory: a whole shard and its inverse index.
use super::{MatchingDirectory, OrderedRecord};
use crate::matching::reserve;
use crate::matching::{FrozenMatchingRecord, MatchingColumn, MatchingHeader, MatchingShard};
use crate::{Error, Result};

/// A whole shard, its inverse index and its cycle leaders.
///
/// Construction proves every colour's permutation is closed and bijective, so
/// a value of this type is always a valid matching directory.
#[derive(Clone, Debug)]
pub struct ShardDirectory {
	shard: MatchingShard,
	/// Record positions sorted by (colour, destination).
	inverse: Vec<usize>,
	/// Whether the record at each position leads its cycle.
	leaders: Vec<bool>,
}
impl ShardDirectory {
	/// Index a whole shard and mark the smallest source of each cycle.
	/// # Errors
	/// Rejects a partial shard, a duplicate destination, a path that does not
	/// close and allocation failure.
	pub fn new(shard: MatchingShard) -> Result<Self> {
		if shard.partition().count() != 1 {
			return Err(Error::Encoding("matching directory needs a whole shard"));
		}
		let records = shard.records();
		let mut inverse = reserve(records.len())?;
		inverse.extend(0..records.len());
		inverse.sort_unstable_by_key(|&position| destination_key(records, position));
		if inverse.windows(2).any(
			|pair| matches!(pair, [a, b] if destination_key(records, *a) == destination_key(records, *b)),
		) {
			return Err(Error::Encoding("matching directory duplicate destination"));
		}
		let mut leaders = reserve(records.len())?;
		leaders.resize(records.len(), false);
		let mut visited = reserve(records.len())?;
		visited.resize(records.len(), false);
		// Records ascend by source, so the first unvisited member of a cycle is
		// its smallest. Destinations are distinct, so a walk that never leaves
		// the records returns to where it started.
		for start in 0..records.len() {
			if visited.get(start) == Some(&true) {
				continue;
			}
			mark(&mut leaders, start)?;
			let mut position = start;
			while !mark(&mut visited, position)? {
				let (color, destination) = destination_key(records, position)
					.ok_or(Error::Encoding("matching directory position"))?;
				position = source_position(records, color, destination)
					.ok_or(Error::Encoding("matching directory open path"))?;
			}
		}
		Ok(Self {
			shard,
			inverse,
			leaders,
		})
	}
	/// The indexed records, sorted by colour, then source.
	#[must_use]
	pub const fn shard(&self) -> &MatchingShard {
		&self.shard
	}
	fn ordered(&self, position: usize) -> Option<OrderedRecord> {
		Some(OrderedRecord {
			record: *self.shard.records().get(position)?,
			leads_cycle: *self.leaders.get(position)?,
		})
	}
}
/// Set one flag, returning whether it was already set.
fn mark(flags: &mut [bool], position: usize) -> Result<bool> {
	flags
		.get_mut(position)
		.map(|flag| std::mem::replace(flag, true))
		.ok_or(Error::Encoding("matching directory position"))
}
fn column(records: &[FrozenMatchingRecord], position: usize) -> Option<MatchingColumn> {
	records.get(position).map(FrozenMatchingRecord::column)
}
fn destination_key(records: &[FrozenMatchingRecord], position: usize) -> Option<(usize, usize)> {
	column(records, position).map(|c| (c.color, c.destination))
}
fn source_position(records: &[FrozenMatchingRecord], color: usize, source: usize) -> Option<usize> {
	records
		.binary_search_by_key(&(color, source), |record| {
			let column = record.column();
			(column.color, column.source)
		})
		.ok()
}
impl MatchingDirectory for ShardDirectory {
	fn header(&self) -> MatchingHeader {
		self.shard.header()
	}
	fn retained_bytes(&self) -> Result<usize> {
		self.inverse
			.capacity()
			.checked_mul(size_of::<usize>())
			.and_then(|n| n.checked_add(self.leaders.capacity()))
			.and_then(|n| n.checked_add(size_of::<Self>()))
			.and_then(|n| n.checked_add(self.shard.storage_bytes().ok()?))
			.ok_or(Error::Budget("matching directory bytes"))
	}
	/// One binary search over the records or the inverse index.
	fn query_work_bound(&self) -> usize {
		usize::try_from(self.inverse.len().max(1).ilog2())
			.unwrap_or(usize::MAX)
			.saturating_add(2)
			.saturating_mul(8)
	}
	fn next_record(
		&self,
		color: usize,
		bound: Option<usize>,
		reverse: bool,
	) -> Result<Option<OrderedRecord>> {
		let position = self.shard.records().partition_point(|record| {
			let column = record.column();
			column.color < color
				|| (column.color == color
					&& bound.map_or(reverse, |bound| {
						if reverse {
							column.source < bound
						} else {
							column.source <= bound
						}
					}))
		});
		let position = if reverse {
			position.checked_sub(1)
		} else {
			Some(position)
		};
		Ok(position
			.and_then(|position| self.ordered(position))
			.filter(|ordered| ordered.record.column().color == color))
	}
	fn forward(&self, color: usize, source: usize) -> Result<Option<FrozenMatchingRecord>> {
		let records = self.shard.records();
		Ok(source_position(records, color, source)
			.and_then(|position| records.get(position))
			.copied())
	}
	fn reverse(&self, color: usize, destination: usize) -> Result<Option<usize>> {
		let records = self.shard.records();
		Ok(self
			.inverse
			.binary_search_by_key(&Some((color, destination)), |&position| {
				destination_key(records, position)
			})
			.ok()
			.and_then(|index| self.inverse.get(index))
			.and_then(|&position| column(records, position))
			.map(|column| column.source))
	}
}
