//! Scalar collective directories; one requested record lives at a time.
use super::{Data, PersistenceError, ResourceLoadLimits, Result, agree, index, reserve, word};
use crate::{Error, qsvt::matching::preprocess::ReverseRecord};
use quest_qsvt::{
	FrozenMatchingRecord, MatchingHeader, MatchingShard, matching_resource::MatchingResource,
};
use quest_sys::mpi::MpiCollectiveLane;
use std::cell::{Cell, RefCell};

pub(super) fn mpi<T>(result: quest_sys::QuestResult<T>) -> T {
	result.unwrap_or_else(|_| quest_sys::mpi::abort_job())
}
pub(super) fn maximum(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	parts: usize,
	value: usize,
) -> Result<usize> {
	let mut maximum = 0;
	for peer in 0..parts {
		let mut packet = if peer == rank { word(value)? } else { 0 }.to_le_bytes();
		mpi(lane.broadcast_bytes(
			i32::try_from(peer).map_err(|_| Error::Overflow)?,
			&mut packet,
		));
		maximum = maximum.max(index(u64::from_le_bytes(packet))?);
	}
	Ok(maximum)
}
#[allow(
	clippy::too_many_lines,
	reason = "Scalar owner routing and collective closure validation form one protocol"
)]
pub(super) fn build_reverse(
	lane: &mut MpiCollectiveLane<'_>,
	shard: &MatchingShard,
	record_capacity: usize,
	limits: ResourceLoadLimits,
) -> Result<(Vec<ReverseRecord>, u64)> {
	let partition = shard.partition();
	let (rank, parts) = (partition.index(), partition.count());
	let records = shard.records();
	let header = shard.header();
	let wire = header
		.record_count
		.checked_mul(
			parts
				.checked_sub(1)
				.and_then(|n| n.checked_mul(8))
				.and_then(|n| n.checked_add(24))
				.ok_or(Error::Overflow)?,
		)
		.and_then(|n| n.checked_add(parts.checked_mul(8)?.checked_mul(parts.saturating_sub(1))?))
		.ok_or(Error::Overflow)?;
	agree(
		lane,
		if wire > limits.max_communication_bytes || header.record_count > limits.max_work {
			Err(PersistenceError::Collective(
				"reverse directory wire/work budget",
			))
		} else {
			Ok(())
		},
	)?;
	let mut reverse = agree(lane, reserve(records.len()))?;
	#[cfg(test)]
	agree(
		lane,
		super::loading::capacity_tests::inflate(&mut reverse, rank, "reverse"),
	)?;
	agree(
		lane,
		super::loading::caught(|| {
			super::loading::admit(record_capacity, reverse.capacity(), limits)
		}),
	)?;
	#[cfg(test)]
	super::loading::capacity_tests::routing();
	let mut valid = true;
	let mut broadcasts = 0u64;
	for sender in 0..parts {
		let mut count = if sender == rank {
			word(records.len())?
		} else {
			0
		}
		.to_le_bytes();
		broadcasts = broadcasts.checked_add(1).ok_or(Error::Overflow)?;
		mpi(lane.broadcast_bytes(
			i32::try_from(sender).map_err(|_| Error::Overflow)?,
			&mut count,
		));
		for ordinal in 0..index(u64::from_le_bytes(count))? {
			let mut owner = [0; 8];
			let mut packet = [0; 24];
			if rank == sender {
				let c = records.get(ordinal).ok_or(Error::Overflow)?.column();
				owner = word(partition.owner(c.destination))?.to_le_bytes();
				for (value, bytes) in [word(c.color)?, word(c.destination)?, word(c.source)?]
					.into_iter()
					.zip(packet.as_chunks_mut::<8>().0)
				{
					bytes.copy_from_slice(&value.to_le_bytes());
				}
			}
			broadcasts = broadcasts.checked_add(1).ok_or(Error::Overflow)?;
			mpi(lane.broadcast_bytes(
				i32::try_from(sender).map_err(|_| Error::Overflow)?,
				&mut owner,
			));
			let receiver = index(u64::from_le_bytes(owner))?;
			if receiver >= parts {
				quest_sys::mpi::abort_job();
			}
			if sender != receiver {
				if rank == sender {
					mpi(lane.send_bytes(
						&packet,
						i32::try_from(receiver).map_err(|_| Error::Overflow)?,
						30220,
					));
				} else if rank == receiver {
					let packet_length = mpi(lane.receive_bytes(
						&mut packet,
						i32::try_from(sender).map_err(|_| Error::Overflow)?,
						30220,
					));
					if packet_length != packet.len() {
						quest_sys::mpi::abort_job();
					}
				}
			}
			if rank == receiver {
				let fields = packet.as_chunks::<8>().0;
				let color = index(u64::from_le_bytes(*fields.first().ok_or(Error::Overflow)?))?;
				let destination =
					index(u64::from_le_bytes(*fields.get(1).ok_or(Error::Overflow)?))?;
				let source = index(u64::from_le_bytes(*fields.get(2).ok_or(Error::Overflow)?))?;
				if records
					.binary_search_by_key(&(color, destination), |r| {
						(r.column().color, r.column().source)
					})
					.is_err()
					|| reverse.len() == records.len()
				{
					valid = false;
				} else {
					reverse.push(ReverseRecord {
						color,
						destination,
						source,
					});
				}
			}
		}
	}
	reverse.sort_unstable_by_key(|r| (r.color, r.destination));
	valid &= reverse.len() == records.len()
		&& !reverse
			.windows(2)
			.any(|pair| matches!(pair,[a,b] if (a.color,a.destination)==(b.color,b.destination)));
	agree(
		lane,
		if valid {
			Ok((reverse, broadcasts))
		} else {
			Err(PersistenceError::Collective(
				"restart permutation is not closed/bijective",
			))
		},
	)
}

pub(super) struct Directory<'a, 'lane> {
	data: &'a Data,
	lane: RefCell<MpiCollectiveLane<'lane>>,
	next_calls: Cell<u64>,
	forward_calls: Cell<u64>,
	reverse_calls: Cell<u64>,
	broadcasts: Cell<u64>,
}
impl std::fmt::Debug for Directory<'_, '_> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("CollectiveMatchingDirectory")
			.field("partition", &self.data.shard.partition())
			.finish_non_exhaustive()
	}
}
impl<'a, 'lane> Directory<'a, 'lane> {
	pub const fn new(data: &'a Data, lane: MpiCollectiveLane<'lane>) -> Self {
		Self {
			data,
			lane: RefCell::new(lane),
			next_calls: Cell::new(0),
			forward_calls: Cell::new(0),
			reverse_calls: Cell::new(0),
			broadcasts: Cell::new(0),
		}
	}
}
impl Directory<'_, '_> {
	pub const fn statistics(&self) -> super::LoadDirectoryStatistics {
		super::LoadDirectoryStatistics {
			next_record_calls: self.next_calls.get(),
			forward_calls: self.forward_calls.get(),
			reverse_calls: self.reverse_calls.get(),
			broadcasts: self.broadcasts.get(),
		}
	}
	fn count(counter: &Cell<u64>) -> quest_qsvt::Result<()> {
		counter.set(
			counter
				.get()
				.checked_add(1)
				.ok_or(quest_qsvt::Error::Budget(
					"loader diagnostic counter overflow",
				))?,
		);
		Ok(())
	}
	fn broadcast(&self, root: i32, packet: &mut [u8]) -> quest_qsvt::Result<()> {
		Self::count(&self.broadcasts)?;
		mpi(self.lane.borrow_mut().broadcast_bytes(root, packet));
		Ok(())
	}
}

/// A presence word followed by the record's ten canonical words.
const PACKET_WORDS: usize = 11;
fn encode(record: Option<FrozenMatchingRecord>) -> quest_qsvt::Result<[u8; 88]> {
	let mut words = [0; PACKET_WORDS];
	if let Some(record) = record {
		let (presence, body) = words.split_at_mut(1);
		presence.fill(1);
		body.copy_from_slice(&record.to_words()?);
	}
	let mut packet = [0; 88];
	for (bytes, word) in packet.as_chunks_mut::<8>().0.iter_mut().zip(words) {
		*bytes = word.to_le_bytes();
	}
	Ok(packet)
}
/// The owner's record, decoded by the record's own definition (ADR-0002).
fn decode(packet: [u8; 88]) -> quest_qsvt::Result<Option<FrozenMatchingRecord>> {
	let mut words = [0; PACKET_WORDS];
	for (word, bytes) in words.iter_mut().zip(packet.as_chunks::<8>().0) {
		*word = u64::from_le_bytes(*bytes);
	}
	let [presence, body @ ..] = words;
	match presence {
		0 => Ok(None),
		1 => FrozenMatchingRecord::from_words(body).map(Some),
		_ => Err(quest_qsvt::Error::Encoding("resource owner lookup failed")),
	}
}
impl MatchingResource for Directory<'_, '_> {
	fn header(&self) -> MatchingHeader {
		self.data.shard.header()
	}
	fn frozen_identity(&self) -> u64 {
		self.data.frozen_identity
	}
	fn retained_bytes(&self) -> quest_qsvt::Result<usize> {
		Ok(self.data.common_bytes)
	}
	fn query_work_bound(&self) -> usize {
		self.data.query_work
	}
	fn query_communication_bound(&self) -> usize {
		self.data.query_wire
	}
	fn next_record(
		&self,
		color: usize,
		bound: Option<usize>,
		reverse: bool,
	) -> quest_qsvt::Result<Option<FrozenMatchingRecord>> {
		Self::count(&self.next_calls)?;
		let records = self.data.shard.records();
		let candidate = if reverse {
			records
				.partition_point(|r| {
					let c = r.column();
					c.color < color || (c.color == color && bound.is_none_or(|b| c.source < b))
				})
				.checked_sub(1)
				.and_then(|i| records.get(i))
		} else {
			records.get(records.partition_point(|r| {
				let c = r.column();
				c.color < color || (c.color == color && bound.is_some_and(|b| c.source <= b))
			}))
		};
		let candidate = candidate
			.map(FrozenMatchingRecord::column)
			.filter(|c| c.color == color)
			.map(|c| c.source);
		let mut selected = None;
		for peer in 0..self.data.shard.partition().count() {
			let mut packet = [0; 16];
			if self.data.shard.partition().index() == peer
				&& let Some(source) = candidate
			{
				packet
					.get_mut(..8)
					.ok_or(quest_qsvt::Error::Encoding("resource candidate packet"))?
					.copy_from_slice(&1u64.to_le_bytes());
				packet
					.get_mut(8..)
					.ok_or(quest_qsvt::Error::Encoding("resource candidate packet"))?
					.copy_from_slice(
						&u64::try_from(source)
							.map_err(|_| quest_qsvt::Error::Budget("resource candidate word"))?
							.to_le_bytes(),
					);
			}
			self.broadcast(
				i32::try_from(peer)
					.map_err(|_| quest_qsvt::Error::Budget("resource owner word"))?,
				&mut packet,
			)?;
			let fields = packet.as_chunks::<8>().0;
			if u64::from_le_bytes(
				*fields
					.first()
					.ok_or(quest_qsvt::Error::Encoding("resource candidate packet"))?,
			) != 0
			{
				let source = usize::try_from(u64::from_le_bytes(
					*fields
						.get(1)
						.ok_or(quest_qsvt::Error::Encoding("resource candidate packet"))?,
				))
				.map_err(|_| quest_qsvt::Error::Budget("resource candidate word"))?;
				selected = Some(selected.map_or(source, |old: usize| {
					if reverse {
						old.max(source)
					} else {
						old.min(source)
					}
				}));
			}
		}
		selected
			.map(|source| self.forward(color, source))
			.transpose()
			.map(Option::flatten)
	}
	fn forward(
		&self,
		color: usize,
		source: usize,
	) -> quest_qsvt::Result<Option<FrozenMatchingRecord>> {
		Self::count(&self.forward_calls)?;
		let partition = self.data.shard.partition();
		let owner = partition.owner(source);
		let mut packet = if owner == partition.index() {
			// An untouched column is absent here; the trait reports it as None.
			let records = self.data.shard.records();
			let record = records
				.binary_search_by_key(&(color, source), |r| (r.column().color, r.column().source))
				.ok()
				.and_then(|i| records.get(i))
				.copied();
			encode(record).unwrap_or_else(|_| {
				let mut error = [0; 88];
				if let Some(first) = error.first_mut() {
					*first = 2;
				}
				error
			})
		} else {
			[0; 88]
		};
		self.broadcast(
			i32::try_from(owner).map_err(|_| quest_qsvt::Error::Budget("resource owner word"))?,
			&mut packet,
		)?;
		decode(packet)
	}
	fn reverse(&self, color: usize, destination: usize) -> quest_qsvt::Result<Option<usize>> {
		Self::count(&self.reverse_calls)?;
		let partition = self.data.shard.partition();
		let owner = partition.owner(destination);
		let mut packet = [0; 16];
		if owner == partition.index()
			&& let Some(record) = self
				.data
				.reverse
				.binary_search_by_key(&(color, destination), |r| (r.color, r.destination))
				.ok()
				.and_then(|i| self.data.reverse.get(i))
		{
			packet
				.get_mut(..8)
				.ok_or(quest_qsvt::Error::Encoding("resource inverse packet"))?
				.copy_from_slice(&1u64.to_le_bytes());
			packet
				.get_mut(8..)
				.ok_or(quest_qsvt::Error::Encoding("resource inverse packet"))?
				.copy_from_slice(
					&u64::try_from(record.source)
						.map_err(|_| quest_qsvt::Error::Budget("resource inverse word"))?
						.to_le_bytes(),
				);
		}
		self.broadcast(
			i32::try_from(owner).map_err(|_| quest_qsvt::Error::Budget("resource owner word"))?,
			&mut packet,
		)?;
		let fields = packet.as_chunks::<8>().0;
		if u64::from_le_bytes(
			*fields
				.first()
				.ok_or(quest_qsvt::Error::Encoding("resource inverse packet"))?,
		) == 0
		{
			Ok(None)
		} else {
			Ok(Some(
				usize::try_from(u64::from_le_bytes(
					*fields
						.get(1)
						.ok_or(quest_qsvt::Error::Encoding("resource inverse packet"))?,
				))
				.map_err(|_| quest_qsvt::Error::Budget("resource inverse word"))?,
			))
		}
	}
}
