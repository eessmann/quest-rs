//! Bounded ownership routing. Each native owner contributes at most B flag pairs,
//! so all per-rank sends/receives contain at most 2B amplitude records even when
//! coefficient or permutation ownership is maximally imbalanced.
mod rounds;
mod transport;

use super::{MatchingAdmission, MatchingLayout, staging::RoutingState};
use crate::collective::MpiCollectiveLane;
use crate::qsvt::source_transform::RoutingStatistics;
use crate::{Complex64, preparation::Retained, values::reserve_vec};
use quest_qsvt::matching::MatchingShard;

const PAIR_LIMIT: usize = 64;
const PACKET_BYTES: usize = 40;
#[derive(Clone, Copy)]
struct Packet {
	destination: usize,
	key: usize,
	index: usize,
	flag: usize,
	value: Complex64,
}
struct Pair {
	key: usize,
	values: [Complex64; 2],
	seen: u8,
}
#[derive(Clone, Copy)]
struct Route {
	rank: usize,
	parts: usize,
	local: usize,
}

fn local_pairs(route: Route, owner: usize, flag: usize) -> crate::Result<usize> {
	let start = owner
		.checked_mul(route.local)
		.ok_or(crate::Error::Overflow)?;
	if flag < route.local {
		route.local.checked_div(2).ok_or(crate::Error::Overflow)
	} else {
		Ok(if start & flag == 0 { route.local } else { 0 })
	}
}
fn local_pair_basis(route: Route, owner: usize, flag: usize, index: usize) -> crate::Result<usize> {
	let start = owner
		.checked_mul(route.local)
		.ok_or(crate::Error::Overflow)?;
	let offset = if flag < route.local {
		// Insert the omitted zero flag bit into the packed local pair index.
		let low = index & flag.saturating_sub(1);
		let high = (index & !flag.saturating_sub(1))
			.checked_mul(2)
			.ok_or(crate::Error::Overflow)?;
		low | high
	} else {
		index
	};
	start.checked_add(offset).ok_or(crate::Error::Overflow)
}

pub(super) struct RoutingWorkspace {
	bases: Vec<usize>,
	input: Vec<Packet>,
	received: Vec<Packet>,
	send_bytes: Vec<u8>,
	receive_bytes: Vec<u8>,
	indices: Vec<i64>,
	values: Vec<quest_sys::QuestComplex>,
	pairs: Vec<Pair>,
}
impl Retained for RoutingWorkspace {
	fn retained_bytes(&self) -> crate::Result<usize> {
		[
			self.bases.retained_bytes()?,
			self.input.retained_bytes()?,
			self.received.retained_bytes()?,
			self.send_bytes.retained_bytes()?,
			self.receive_bytes.retained_bytes()?,
			self.indices.retained_bytes()?,
			self.values.retained_bytes()?,
			self.pairs.retained_bytes()?,
		]
		.into_iter()
		.try_fold(0_usize, usize::checked_add)
		.ok_or(crate::Error::Overflow)
	}
}
impl RoutingWorkspace {
	/// What [`Self::new`] asks for.
	pub(super) fn bytes() -> crate::Result<usize> {
		let amplitudes = PAIR_LIMIT.checked_mul(2).ok_or(crate::Error::Overflow)?;
		amplitudes
			.checked_mul(
				size_of::<Packet>()
					.saturating_mul(2)
					.saturating_add(PACKET_BYTES.saturating_mul(2))
					.saturating_add(size_of::<i64>())
					.saturating_add(size_of::<quest_sys::QuestComplex>()),
			)
			.and_then(|n| {
				n.checked_add(
					PAIR_LIMIT.checked_mul(size_of::<usize>().saturating_add(size_of::<Pair>()))?,
				)
			})
			.ok_or(crate::Error::Overflow)
	}
	pub(super) fn new() -> crate::Result<Self> {
		let amplitudes = PAIR_LIMIT.checked_mul(2).ok_or(crate::Error::Overflow)?;
		let bytes = amplitudes
			.checked_mul(PACKET_BYTES)
			.ok_or(crate::Error::Overflow)?;
		Ok(Self {
			bases: reserve_vec(PAIR_LIMIT)?,
			input: reserve_vec(amplitudes)?,
			received: reserve_vec(amplitudes)?,
			send_bytes: reserve_vec(bytes)?,
			receive_bytes: reserve_vec(bytes)?,
			indices: reserve_vec(amplitudes)?,
			values: reserve_vec(amplitudes)?,
			pairs: reserve_vec(PAIR_LIMIT)?,
		})
	}
}

pub(super) struct BatchExecution<'a, 'input, 'output> {
	pub(super) layout: &'a MatchingLayout<'a>,
	pub(super) shard: &'a MatchingShard,
	pub(super) state: RoutingState<'a, 'input, 'output>,
	pub(super) admitted: &'a MatchingAdmission<'a>,
}
impl RoutingWorkspace {
	pub(super) fn apply(
		&mut self,
		lane: &mut MpiCollectiveLane<'_>,
		execution: &mut BatchExecution<'_, '_, '_>,
	) -> crate::Result<RoutingStatistics> {
		let mut statistics = RoutingStatistics::default();
		let flag = execution.layout.flag()?;
		let controls = execution.admitted.controls;
		let route = Route {
			rank: execution.shard.partition().index(),
			parts: execution.shard.partition().count(),
			local: execution.state.local_amplitudes(),
		};
		// Only the active native state owner traverses its partition. Other ranks
		// run bounded transport rounds without reconstructing another owner's bases.
		for owner in 0..route.parts {
			let count = local_pairs(route, owner, flag)?;
			for start in (0..count).step_by(PAIR_LIMIT) {
				self.bases.clear();
				if owner == route.rank {
					let end = start.saturating_add(PAIR_LIMIT).min(count);
					for index in start..end {
						let basis = local_pair_basis(route, owner, flag, index)?;
						statistics.local_pair_candidates =
							statistics.local_pair_candidates.saturating_add(1);
						if basis & controls.mask() == controls.value() {
							self.bases.push(basis);
						}
					}
				}
				// Only the owner selects bases, so it alone decides whether the round runs.
				let mut empty = [u8::from(self.bases.is_empty())];
				lane.broadcast_bytes(
					i32::try_from(owner).map_err(|_| crate::Error::Overflow)?,
					&mut empty,
				);
				if empty == [1] {
					continue;
				}
				self.coefficient_requests(execution, route)?;
				self.exchange(lane, route, &mut statistics)?;
				// Retain only this coefficient owner's keys for the bounded round.
				if self.received.len() > PAIR_LIMIT {
					return Err(crate::Error::Value(
						"matching coefficient key batch exceeds bound",
					));
				}
				self.bases.clear();
				self.bases
					.extend(self.received.iter().map(|packet| packet.key));
				self.bases.sort_unstable();
				self.apply_batch(lane, execution, &mut statistics)?;
			}
		}
		Ok(statistics)
	}
}

#[cfg(test)]
mod partition_tests {
	use super::*;
	#[test]
	fn local_pair_iteration_is_disjoint_complete_with_high_and_low_flags() {
		for parts in [1usize, 2, 4, 8] {
			for flag in [1usize, 4, 32, 64] {
				let local = 128 / parts;
				let mut all = Vec::new();
				for rank in 0..parts {
					let route = Route { rank, parts, local };
					let pairs = local_pairs(route, rank, flag).unwrap();
					let indices: Vec<_> = (0..pairs)
						.map(|index| local_pair_basis(route, rank, flag, index).unwrap())
						.collect();
					assert!(indices.iter().all(|&basis| basis / local == rank));
					assert!(indices.windows(2).all(|pair| pair[0] < pair[1]));
					all.extend(indices);
				}
				assert_eq!(
					all,
					(0..128)
						.filter(|basis| basis & flag == 0)
						.collect::<Vec<_>>()
				);
			}
		}
	}
}
