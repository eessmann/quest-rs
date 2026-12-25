//! Collective coverage, permutation-closure and peak-memory admission for matchings.
use super::transport::{get, put, reduce_coverage, transfer};
use crate::qsvt::matching::batched::RoutingWorkspace;
use crate::{
	QubitCount,
	collective::{CollectiveEnvironment, MpiCollectiveLane, NodePlacement, Step},
	environment::{Reservation, RuntimeResources},
};
use quest_qsvt::matching::{FrozenMatchingRecord, MatchingShard};

type MatchingStep<'s, 'comm, 'runtime> = Step<'s, CollectiveEnvironment<'comm, 'runtime>>;

/// Every rank's records together must be exactly the ones the header describes.
pub(super) fn admit_coverage(
	step: &mut MatchingStep<'_, '_, '_>,
	shard: &MatchingShard,
) -> crate::Result<()> {
	let own = shard.coverage().map_err(|_| crate::Error::Overflow)?;
	let total = step.exchange(|lane| reduce_coverage(lane, shard.partition(), own))?;
	total
		.check(shard.header())
		.map_err(|_| crate::Error::Value("matching payload differs from its header"))
}
fn admit_validation_capacity(
	step: &mut MatchingStep<'_, '_, '_>,
	incoming_capacity: usize,
	resources: &RuntimeResources,
	validation: &mut Reservation<'_>,
	count: QubitCount,
	parts: usize,
	placement: NodePlacement,
) -> crate::Result<()> {
	let bytes = incoming_capacity
		.checked_mul(size_of::<(usize, usize)>())
		.ok_or(crate::Error::Overflow)?;
	// The validation charge was taken before `incoming` was allocated, and covers it.
	validation.shrink_to(bytes)?;
	let baseline = resources
		.allocated_bytes()
		.checked_sub(validation.bytes())
		.ok_or(crate::Error::Overflow)?;
	let runtime = preparation_scratch_bytes(count, parts, 0)?;
	let peak = baseline
		.checked_add(validation.bytes().max(runtime))
		.ok_or(crate::Error::Overflow)?;
	admit_rank_peak(step, resources, peak, placement)
}
const fn record_key(record: &FrozenMatchingRecord) -> (usize, usize) {
	let column = record.column();
	(column.color, column.source)
}
// Only counts are broadcast. Completion columns travel directly to their
// destination owner, which checks uniqueness and exact closure against its keys.
pub(super) fn admit_permutation(
	step: &mut MatchingStep<'_, '_, '_>,
	shard: &MatchingShard,
	resources: &RuntimeResources,
	validation: &mut Reservation<'_>,
	count: QubitCount,
	placement: NodePlacement,
) -> crate::Result<()> {
	let parts = shard.partition().count();
	let incoming = crate::values::reserve_vec::<(usize, usize)>(shard.records().len())?;
	admit_validation_capacity(
		step,
		incoming.capacity(),
		resources,
		validation,
		count,
		parts,
		placement,
	)?;
	let (mut incoming, mut valid) =
		step.exchange(|lane| route_completion(lane, shard, incoming))?;
	incoming.sort_unstable();
	if incoming.windows(2).any(|pair| matches!(pair,[a,b] if a==b)) {
		valid = false;
	}
	if incoming.len() != shard.records().len() {
		valid = false;
	}
	if !valid {
		return Err(crate::Error::Value(
			"matching completion is not a closed bijection",
		));
	}
	Ok(())
}
/// Route every record's completion key to its destination owner.
fn route_completion(
	lane: &mut MpiCollectiveLane<'_>,
	shard: &MatchingShard,
	mut incoming: Vec<(usize, usize)>,
) -> crate::Result<(Vec<(usize, usize)>, bool)> {
	let rank = shard.partition().index();
	let parts = shard.partition().count();
	let mut valid = true;
	for sender in 0..parts {
		let mut count = u64::try_from(if sender == rank {
			shard.records().len()
		} else {
			0
		})
		.map_err(|_| crate::Error::Overflow)?
		.to_le_bytes();
		lane.broadcast_bytes(
			i32::try_from(sender).map_err(|_| crate::Error::Overflow)?,
			&mut count,
		);
		let count =
			usize::try_from(u64::from_le_bytes(count)).map_err(|_| crate::Error::Overflow)?;
		for index in 0..count {
			for receiver in 0..parts {
				let mut packet = [0u8; 24];
				if rank == sender {
					let record = shard
						.records()
						.get(index)
						.ok_or(crate::Error::Value("matching shard record index"))?
						.column();
					if shard.partition().owner(record.destination) == receiver {
						put(&mut packet, 0, 1)?;
						put(
							&mut packet,
							1,
							u64::try_from(record.color).map_err(|_| crate::Error::Overflow)?,
						)?;
						put(
							&mut packet,
							2,
							u64::try_from(record.destination)
								.map_err(|_| crate::Error::Overflow)?,
						)?;
					}
				}
				transfer(lane, rank, sender, receiver, &mut packet)?;
				if rank == receiver && get(&packet, 0)? == 1 {
					let key = (
						usize::try_from(get(&packet, 1)?).map_err(|_| crate::Error::Overflow)?,
						usize::try_from(get(&packet, 2)?).map_err(|_| crate::Error::Overflow)?,
					);
					if incoming.len() >= shard.records().len() {
						valid = false;
					} else {
						incoming.push(key);
					}
					if shard
						.records()
						.binary_search_by_key(&key, record_key)
						.is_err()
					{
						valid = false;
					}
				}
			}
		}
	}
	Ok((incoming, valid))
}

/// Shared requested-capacity preparation formula; actual vectors are reconciled separately.
pub fn preparation_scratch_bytes(
	count: QubitCount,
	parts: usize,
	records: usize,
) -> crate::Result<usize> {
	let validation = records
		.checked_mul(size_of::<(usize, usize)>())
		.and_then(|n| n.checked_add(quest_qsvt::matching::RECORD_FINGERPRINT_SCRATCH_BYTES))
		.ok_or(crate::Error::Overflow)?;
	let state = owned_scratch_bytes(count, parts)?;
	let runtime = RoutingWorkspace::bytes()?
		.checked_add(state)
		.ok_or(crate::Error::Overflow)?;
	Ok(validation.max(runtime))
}

fn owned_scratch_bytes(count: QubitCount, parts: usize) -> crate::Result<usize> {
	if !parts.is_power_of_two() || count.dimension() < parts {
		return Err(crate::Error::Value(
			"matching communicator or state dimension",
		));
	}
	crate::values::bytes_for(
		count
			.dimension()
			.checked_div(parts)
			.ok_or(crate::Error::Overflow)?,
		4,
	)
}

pub(super) fn admit_peak(
	step: &mut MatchingStep<'_, '_, '_>,
	resources: &RuntimeResources,
	shard: &MatchingShard,
	count: QubitCount,
	placement: NodePlacement,
) -> crate::Result<()> {
	let scratch =
		preparation_scratch_bytes(count, shard.partition().count(), shard.records().len())?;
	let peak = resources
		.allocated_bytes()
		.checked_add(scratch)
		.ok_or(crate::Error::Overflow)?;
	admit_rank_peak(step, resources, peak, placement)
}

/// A peak this rank only predicts must fit its budget; the most loaded rank's, its node.
fn admit_rank_peak(
	step: &mut MatchingStep<'_, '_, '_>,
	resources: &RuntimeResources,
	peak: usize,
	placement: NodePlacement,
) -> crate::Result<()> {
	if peak > resources.memory_budget().bytes() {
		return Err(crate::Error::Budget {
			requested: peak,
			available: resources.memory_budget().bytes(),
		});
	}
	let node_peak = step.agree_max(peak)?;
	placement.admit_node_peak(node_peak, step.ranks())
}
