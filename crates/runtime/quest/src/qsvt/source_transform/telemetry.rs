//! What one completed apply actually did on this rank, in fixed storage.

/// The matching router's counters for one apply on this rank. On a single process
/// nothing is routed, so every counter is zero.
#[derive(Debug, Clone, Copy, Default)]
pub struct RoutingStatistics {
	pub batches: usize,
	/// Flag-zero basis candidates visited by this native state owner only.
	pub local_pair_candidates: usize,
	pub maximum_batch_pairs: usize,
	pub maximum_routed_amplitudes: usize,
	pub coordination_calls: usize,
	pub indexed_reads: usize,
	pub indexed_writes: usize,
	/// Application bytes sent by this rank, including batch counts; saturates on overflow.
	/// Excludes MPI protocol overhead and separate collective/native traffic.
	pub point_to_point_sent_bytes: usize,
	/// Application bytes received by this rank, with the same exclusions as sent bytes.
	pub point_to_point_received_bytes: usize,
}

/// Cumulative counters of one completed apply.
///
/// Only matching application routing is included. Response gates, projector phases,
/// a weighted sum's preparation gates, the step's agreements, `QuEST`'s own traffic
/// and the MPI protocol are excluded. Counts are local-rank facts; global reductions
/// require separate checked accounting.
#[derive(Debug, Clone, Copy)]
pub struct RoutingTelemetry {
	/// Source applies the transform dispatched; zero for a source's standalone apply.
	pub source_queries: usize,
	/// Matching applies dispatched: one per query of a matching, one per selected
	/// term per query of a weighted sum.
	pub child_events: usize,
	/// Summed counters and maximum peak fields across those matching applies.
	pub routing: RoutingStatistics,
	/// True only when every included counter is exact under the inherited router model.
	/// False means the numbers are conservative lower bounds: a counter reached
	/// `usize::MAX` or aggregation overflowed. Excluded traffic is never a measured zero.
	pub exact: bool,
}
impl Default for RoutingTelemetry {
	fn default() -> Self {
		Self {
			source_queries: 0,
			child_events: 0,
			routing: RoutingStatistics::default(),
			exact: true,
		}
	}
}
const fn sum(left: usize, right: usize) -> (usize, bool) {
	let mut exact = left != usize::MAX && right != usize::MAX;
	match left.checked_add(right) {
		Some(value) if value < usize::MAX => (value, exact),
		_ => {
			exact = false;
			(usize::MAX, exact)
		}
	}
}
fn maximum(left: usize, right: usize) -> (usize, bool) {
	let exact = left != usize::MAX && right != usize::MAX;
	(left.max(right), exact)
}
impl RoutingTelemetry {
	fn routing(&mut self, next: RoutingStatistics) {
		let current = &mut self.routing;
		let exact = &mut self.exact;
		let mut apply = |target: &mut usize, rhs: usize, op: fn(usize, usize) -> (usize, bool)| {
			let (value, ok) = op(*target, rhs);
			*target = value;
			*exact &= ok;
		};
		apply(&mut current.batches, next.batches, sum);
		apply(
			&mut current.local_pair_candidates,
			next.local_pair_candidates,
			sum,
		);
		apply(
			&mut current.maximum_batch_pairs,
			next.maximum_batch_pairs,
			maximum,
		);
		apply(
			&mut current.maximum_routed_amplitudes,
			next.maximum_routed_amplitudes,
			maximum,
		);
		apply(
			&mut current.coordination_calls,
			next.coordination_calls,
			sum,
		);
		apply(&mut current.indexed_reads, next.indexed_reads, sum);
		apply(&mut current.indexed_writes, next.indexed_writes, sum);
		apply(
			&mut current.point_to_point_sent_bytes,
			next.point_to_point_sent_bytes,
			sum,
		);
		apply(
			&mut current.point_to_point_received_bytes,
			next.point_to_point_received_bytes,
			sum,
		);
	}
	/// One matching apply.
	pub(in crate::qsvt) fn matching(statistics: RoutingStatistics) -> Self {
		let mut telemetry = Self {
			child_events: 1,
			..Self::default()
		};
		telemetry.routing(statistics);
		telemetry
	}
	/// A part's apply, within this one.
	pub(in crate::qsvt) fn part(&mut self, next: Self) {
		self.exact &= next.exact;
		let (events, ok) = sum(self.child_events, next.child_events);
		self.child_events = events;
		self.exact &= ok;
		self.routing(next.routing);
	}
	/// One query of the transform's source.
	pub(super) fn query(&mut self, next: Self) {
		let (queries, ok) = sum(self.source_queries, 1);
		self.source_queries = queries;
		self.exact &= ok;
		self.part(next);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn routing_rollup_counts_every_event_and_uses_maxima_for_peaks() {
		let mut lcu = RoutingTelemetry::default();
		let first = RoutingStatistics {
			batches: 2,
			local_pair_candidates: 17,
			maximum_batch_pairs: 8,
			maximum_routed_amplitudes: 12,
			coordination_calls: 3,
			indexed_reads: 6,
			indexed_writes: 10,
			point_to_point_sent_bytes: 48,
			point_to_point_received_bytes: 24,
		};
		let second = RoutingStatistics {
			batches: 3,
			maximum_batch_pairs: 4,
			maximum_routed_amplitudes: 20,
			..first
		};
		lcu.part(RoutingTelemetry::matching(first));
		lcu.part(RoutingTelemetry::matching(second));
		assert_eq!(lcu.source_queries, 0);
		assert_eq!(lcu.child_events, 2);
		assert!(lcu.exact);
		assert_eq!(lcu.routing.batches, 5);
		assert_eq!(lcu.routing.local_pair_candidates, 34);
		assert_eq!(lcu.routing.maximum_batch_pairs, 8);
		assert_eq!(lcu.routing.maximum_routed_amplitudes, 20);
		assert_eq!(lcu.routing.coordination_calls, 6);
		assert_eq!(lcu.routing.indexed_reads, 12);
		assert_eq!(lcu.routing.indexed_writes, 20);
		assert_eq!(lcu.routing.point_to_point_sent_bytes, 96);
		assert_eq!(lcu.routing.point_to_point_received_bytes, 48);
		let mut transform = RoutingTelemetry::default();
		transform.query(lcu);
		transform.query(lcu);
		assert_eq!(transform.source_queries, 2);
		assert_eq!(transform.child_events, 4);
		assert_eq!(transform.routing.batches, 10);
		assert_eq!(transform.routing.maximum_routed_amplitudes, 20);
		assert_eq!(transform.routing.point_to_point_sent_bytes, 192);
		assert!(transform.exact);
	}

	#[test]
	fn inherited_limits_and_checked_overflow_remain_visible_lower_bounds() {
		let mut inherited = RoutingTelemetry::default();
		inherited.part(RoutingTelemetry::matching(RoutingStatistics {
			indexed_reads: usize::MAX,
			..RoutingStatistics::default()
		}));
		assert!(!inherited.exact);
		assert_eq!(inherited.routing.indexed_reads, usize::MAX);
		let mut sum = RoutingTelemetry::default();
		for bytes in [usize::MAX - 1, 2] {
			sum.part(RoutingTelemetry::matching(RoutingStatistics {
				point_to_point_sent_bytes: bytes,
				..RoutingStatistics::default()
			}));
		}
		assert!(!sum.exact);
		assert_eq!(sum.routing.point_to_point_sent_bytes, usize::MAX);
		assert_eq!(sum.child_events, 2);
		let mut transform = RoutingTelemetry::default();
		transform.query(sum);
		assert!(!transform.exact);
		assert_eq!(transform.routing.point_to_point_sent_bytes, usize::MAX);
		let empty = RoutingTelemetry::default();
		assert!(empty.exact);
		assert_eq!(empty.source_queries, 0);
		assert_eq!(empty.child_events, 0);
		assert_eq!(empty.routing.point_to_point_sent_bytes, 0);
	}
	#[test]
	fn reaching_the_counter_limit_is_conservatively_inexact() {
		let mut total = RoutingTelemetry::default();
		for bytes in [usize::MAX - 1, 1] {
			total.part(RoutingTelemetry::matching(RoutingStatistics {
				point_to_point_received_bytes: bytes,
				..RoutingStatistics::default()
			}));
		}
		assert_eq!(total.routing.point_to_point_received_bytes, usize::MAX);
		assert!(!total.exact);
	}
	#[test]
	fn every_inherited_counter_and_peak_limit_is_marked() {
		let fields: [fn(&mut RoutingStatistics); 9] = [
			|s| s.batches = usize::MAX,
			|s| s.local_pair_candidates = usize::MAX,
			|s| s.maximum_batch_pairs = usize::MAX,
			|s| s.maximum_routed_amplitudes = usize::MAX,
			|s| s.coordination_calls = usize::MAX,
			|s| s.indexed_reads = usize::MAX,
			|s| s.indexed_writes = usize::MAX,
			|s| s.point_to_point_sent_bytes = usize::MAX,
			|s| s.point_to_point_received_bytes = usize::MAX,
		];
		for field in fields {
			let mut input = RoutingStatistics::default();
			field(&mut input);
			let mut total = RoutingTelemetry::default();
			total.part(RoutingTelemetry::matching(input));
			assert!(!total.exact);
		}
		let mut events = RoutingTelemetry {
			child_events: usize::MAX - 1,
			source_queries: usize::MAX - 1,
			..Default::default()
		};
		events.part(RoutingTelemetry::matching(RoutingStatistics::default()));
		events.query(RoutingTelemetry::default());
		assert_eq!(events.child_events, usize::MAX);
		assert_eq!(events.source_queries, usize::MAX);
		assert!(!events.exact);
	}
}
