//! The reverse directory, built only to check that every permutation closes.
use super::{LoadStep, PersistenceError, PersistenceLimits, Result, index, reserve, word};
use crate::{Error, collective::MpiCollectiveLane, qsvt::matching::preprocess::ReverseRecord};
use quest_qsvt::matching::{CyclicPartition, FrozenMatchingRecord, MatchingShard};

#[allow(
	clippy::too_many_lines,
	reason = "Scalar owner routing and collective closure validation form one protocol"
)]
pub(super) fn build_reverse(
	step: &mut LoadStep<'_, '_>,
	shard: &MatchingShard,
	record_capacity: usize,
	limits: PersistenceLimits,
) -> Result<(Vec<ReverseRecord>, u64)> {
	let partition = shard.partition();
	let parts = partition.count();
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
	if wire > limits.max_communication_bytes || header.record_count > limits.max_work {
		return Err(PersistenceError::Collective(
			"reverse directory wire/work budget",
		));
	}
	let reverse = reserve(records.len())?;
	super::loading::admit(record_capacity, reverse.capacity(), limits)?;
	let (mut reverse, mut valid, broadcasts) =
		step.exchange(|lane| route_reverse(lane, partition, records, reverse))?;
	reverse.sort_unstable_by_key(|r| (r.color, r.destination));
	valid &= reverse.len() == records.len()
		&& !reverse
			.windows(2)
			.any(|pair| matches!(pair,[a,b] if (a.color,a.destination)==(b.color,b.destination)));
	if !valid {
		return Err(PersistenceError::Collective(
			"restart permutation is not closed/bijective",
		));
	}
	Ok((reverse, broadcasts))
}
/// Route each record's inverse entry to its destination owner.
fn route_reverse(
	lane: &mut MpiCollectiveLane<'_>,
	partition: CyclicPartition,
	records: &[FrozenMatchingRecord],
	mut reverse: Vec<ReverseRecord>,
) -> Result<(Vec<ReverseRecord>, bool, u64)> {
	let (rank, parts) = (partition.index(), partition.count());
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
		lane.broadcast_bytes(
			i32::try_from(sender).map_err(|_| Error::Overflow)?,
			&mut count,
		);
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
			lane.broadcast_bytes(
				i32::try_from(sender).map_err(|_| Error::Overflow)?,
				&mut owner,
			);
			let receiver = index(u64::from_le_bytes(owner))?;
			if receiver >= parts {
				return Err(PersistenceError::Collective("reverse directory owner"));
			}
			if sender != receiver {
				if rank == sender {
					lane.send_bytes(
						&packet,
						i32::try_from(receiver).map_err(|_| Error::Overflow)?,
						30220,
					)?;
				} else if rank == receiver {
					let packet_length = lane.receive_bytes(
						&mut packet,
						i32::try_from(sender).map_err(|_| Error::Overflow)?,
						30220,
					)?;
					if packet_length != packet.len() {
						return Err(PersistenceError::Collective("reverse directory packet"));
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
	Ok((reverse, valid, broadcasts))
}
