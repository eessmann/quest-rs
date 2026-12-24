//! Request, response, pair rotation and output routing phases for matching batches.
use super::{BatchExecution, Packet, Pair, Route, RoutingWorkspace};
use crate::Complex64;
use crate::collective::MpiCollectiveLane;
use crate::qsvt::source_transform::RoutingStatistics;

impl RoutingWorkspace {
	pub(super) fn coefficient_requests(
		&mut self,
		execution: &BatchExecution<'_, '_, '_>,
		route: Route,
	) -> crate::Result<()> {
		self.input.clear();
		for &basis in &self.bases {
			let source = execution
				.layout
				.extract(basis, execution.layout.system_range())?;
			self.input.push(Packet {
				destination: source
					.checked_rem(route.parts)
					.ok_or(crate::Error::Overflow)?,
				key: basis,
				index: basis,
				flag: 0,
				value: Complex64::new(0.0, 0.0),
			});
		}
		Ok(())
	}

	fn requests(
		&mut self,
		execution: &BatchExecution<'_, '_, '_>,
		route: Route,
	) -> crate::Result<()> {
		let flag = execution.layout.flag()?;
		self.input.clear();
		for &basis in &self.bases {
			let source = execution
				.layout
				.extract(basis, execution.layout.system_range())?;
			if source.checked_rem(route.parts) != Some(route.rank) {
				continue;
			}
			let color = execution
				.layout
				.extract(basis, execution.layout.color_range())?;
			let column = execution
				.shard
				.record(color, source)
				.map(|record| record.column())
				.map_err(|_| crate::Error::Value("matching batch coefficient owner"))?;
			let input = if execution.admitted.adjoint {
				execution.layout.replace_system(basis, column.destination)?
			} else {
				basis
			};
			for (flag_index, index) in [(0, input), (1, input | flag)] {
				self.input.push(Packet {
					destination: index
						.checked_div(route.local)
						.ok_or(crate::Error::Overflow)?,
					key: basis,
					index,
					flag: flag_index,
					value: Complex64::new(0.0, 0.0),
				});
			}
		}
		Ok(())
	}
	fn responses(
		&mut self,
		execution: &BatchExecution<'_, '_, '_>,
		route: Route,
	) -> crate::Result<()> {
		self.input.clear();
		for (packet, value) in self.received.iter().zip(&self.values) {
			let source = execution
				.layout
				.extract(packet.key, execution.layout.system_range())?;
			self.input.push(Packet {
				destination: source
					.checked_rem(route.parts)
					.ok_or(crate::Error::Overflow)?,
				value: Complex64::new(value.re, value.im),
				..*packet
			});
		}
		Ok(())
	}
	fn pairs(&mut self, execution: &BatchExecution<'_, '_, '_>, route: Route) -> crate::Result<()> {
		self.pairs.clear();
		for &basis in &self.bases {
			let source = execution
				.layout
				.extract(basis, execution.layout.system_range())?;
			if source.checked_rem(route.parts) == Some(route.rank) {
				self.pairs.push(Pair {
					key: basis,
					values: [Complex64::new(0.0, 0.0); 2],
					seen: 0,
				});
			}
		}
		for packet in &self.received {
			let pair = self
				.pairs
				.binary_search_by_key(&packet.key, |pair| pair.key)
				.ok()
				.and_then(|index| self.pairs.get_mut(index))
				.ok_or(crate::Error::Value("matching response key"))?;
			let flag_bit = 1u8
				.checked_shl(u32::try_from(packet.flag).map_err(|_| crate::Error::Overflow)?)
				.ok_or(crate::Error::Overflow)?;
			if packet.flag > 1 || pair.seen & flag_bit != 0 {
				return Err(crate::Error::Value("duplicate matching flag response"));
			}
			*pair
				.values
				.get_mut(packet.flag)
				.ok_or(crate::Error::Value("matching response flag"))? = packet.value;
			pair.seen |= flag_bit;
		}
		Ok(())
	}
	fn outputs(
		&mut self,
		execution: &BatchExecution<'_, '_, '_>,
		route: Route,
	) -> crate::Result<()> {
		let flag = execution.layout.flag()?;
		self.input.clear();
		for pair in &self.pairs {
			if pair.seen != 3 {
				return Err(crate::Error::Value("missing matching flag response"));
			}
			let source = execution
				.layout
				.extract(pair.key, execution.layout.system_range())?;
			let color = execution
				.layout
				.extract(pair.key, execution.layout.color_range())?;
			let column = execution
				.shard
				.record(color, source)
				.map(|record| record.column())
				.map_err(|_| crate::Error::Value("matching batch coefficient"))?;
			let output = if execution.admitted.adjoint {
				pair.key
			} else {
				execution
					.layout
					.replace_system(pair.key, column.destination)?
			};
			let result = column.rotate(pair.values, execution.admitted.adjoint);
			for (flag_index, index) in [(0, output), (1, output | flag)] {
				self.input.push(Packet {
					destination: index
						.checked_div(route.local)
						.ok_or(crate::Error::Overflow)?,
					key: pair.key,
					index,
					flag: flag_index,
					value: *result
						.get(flag_index)
						.ok_or(crate::Error::Value("matching output flag"))?,
				});
			}
		}
		Ok(())
	}
	pub(super) fn apply_batch(
		&mut self,
		lane: &mut MpiCollectiveLane<'_>,
		execution: &mut BatchExecution<'_, '_, '_>,
		statistics: &mut RoutingStatistics,
	) -> crate::Result<()> {
		let route = Route {
			rank: execution.shard.partition().index(),
			parts: execution.shard.partition().count(),
			local: execution.state.local_amplitudes(),
		};
		self.requests(execution, route)?;
		self.exchange(lane, route, statistics)?;
		self.read_indices(&execution.state, route)?;
		statistics.indexed_reads = statistics
			.indexed_reads
			.saturating_add(usize::from(!self.indices.is_empty()));
		self.responses(execution, route)?;
		self.exchange(lane, route, statistics)?;
		self.pairs(execution, route)?;
		self.outputs(execution, route)?;
		self.exchange(lane, route, statistics)?;
		self.write_indices(&mut execution.state, route)?;
		statistics.indexed_writes = statistics
			.indexed_writes
			.saturating_add(usize::from(!self.indices.is_empty()));
		statistics.maximum_batch_pairs = statistics.maximum_batch_pairs.max(self.bases.len());
		statistics.batches = statistics.batches.saturating_add(1);
		Ok(())
	}
}
