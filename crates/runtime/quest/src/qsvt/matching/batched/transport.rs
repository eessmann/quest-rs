//! Bounded packet exchange and indexed native reads/writes for matching batches.
use super::{PACKET_BYTES, PAIR_LIMIT, Packet, Route, RoutingWorkspace};
use crate::Complex64;
use crate::collective::MpiCollectiveLane;
use crate::qsvt::matching::{collective::get, staging::RoutingState};
use crate::qsvt::source_transform::RoutingStatistics;

impl RoutingWorkspace {
	pub(super) fn exchange(
		&mut self,
		lane: &mut MpiCollectiveLane<'_>,
		route: Route,
		statistics: &mut RoutingStatistics,
	) -> crate::Result<()> {
		let limit = PAIR_LIMIT.checked_mul(2).ok_or(crate::Error::Overflow)?;
		if self.input.len() > limit {
			return Err(crate::Error::Value("matching send batch exceeds bound"));
		}
		self.received.clear();
		for offset in 0..route.parts {
			let peer = route.rank ^ offset;
			if peer == route.rank {
				self.received.extend(
					self.input
						.iter()
						.filter(|packet| packet.destination == peer)
						.copied(),
				);
				continue;
			}
			self.send_bytes.clear();
			for packet in self
				.input
				.iter()
				.filter(|packet| packet.destination == peer)
			{
				for word in [
					u64::try_from(packet.key).map_err(|_| crate::Error::Overflow)?,
					u64::try_from(packet.index).map_err(|_| crate::Error::Overflow)?,
					u64::try_from(packet.flag).map_err(|_| crate::Error::Overflow)?,
					packet.value.re.to_bits(),
					packet.value.im.to_bits(),
				] {
					self.send_bytes.extend_from_slice(&word.to_le_bytes());
				}
			}
			let count = u64::try_from(
				self.send_bytes
					.len()
					.checked_div(PACKET_BYTES)
					.ok_or(crate::Error::Overflow)?,
			)
			.map_err(|_| crate::Error::Overflow)?
			.to_le_bytes();
			let mut incoming = [0u8; 8];
			let peer = i32::try_from(peer).map_err(|_| crate::Error::Overflow)?;
			let received = lane.send_receive_bytes(&count, peer, 3020, &mut incoming)?;
			if received != incoming.len() {
				return Err(crate::Error::Value("matching batch count payload"));
			}
			let count = usize::try_from(u64::from_le_bytes(incoming))
				.map_err(|_| crate::Error::Overflow)?;
			if count > limit.saturating_sub(self.received.len()) {
				return Err(crate::Error::Value("matching receive batch exceeds bound"));
			}
			let bytes = count
				.checked_mul(PACKET_BYTES)
				.ok_or(crate::Error::Overflow)?;
			self.receive_bytes.resize(bytes, 0);
			self.exchange_frames(lane, peer)?;
			for bytes in self.receive_bytes.as_chunks::<PACKET_BYTES>().0 {
				self.received.push(Packet {
					destination: route.rank,
					key: usize::try_from(get(bytes, 0)?).map_err(|_| crate::Error::Overflow)?,
					index: usize::try_from(get(bytes, 1)?).map_err(|_| crate::Error::Overflow)?,
					flag: usize::try_from(get(bytes, 2)?).map_err(|_| crate::Error::Overflow)?,
					value: Complex64::new(
						f64::from_bits(get(bytes, 3)?),
						f64::from_bits(get(bytes, 4)?),
					),
				});
			}
			statistics.coordination_calls = statistics.coordination_calls.saturating_add(2);
			statistics.point_to_point_sent_bytes = statistics
				.point_to_point_sent_bytes
				.saturating_add(size_of::<u64>())
				.saturating_add(self.send_bytes.len());
			statistics.point_to_point_received_bytes = statistics
				.point_to_point_received_bytes
				.saturating_add(incoming.len())
				.saturating_add(bytes);
		}
		statistics.maximum_routed_amplitudes = statistics
			.maximum_routed_amplitudes
			.max(self.received.len())
			.max(self.input.len());
		Ok(())
	}
	fn exchange_frames(
		&mut self,
		lane: &mut MpiCollectiveLane<'_>,
		peer: i32,
	) -> crate::Result<()> {
		// The immutable workspace bound currently makes this one frame. Keep
		// native-count chunking explicit if the admitted batch bound grows.
		for frame in crate::native_admission::CountChunks::new(
			self.send_bytes.len().max(self.receive_bytes.len()),
			1,
		)? {
			let send = self
				.send_bytes
				.get(frame.start.min(self.send_bytes.len())..frame.end.min(self.send_bytes.len()))
				.ok_or(crate::Error::Overflow)?;
			let receive_len = self.receive_bytes.len();
			let receive = self
				.receive_bytes
				.get_mut(frame.start.min(receive_len)..frame.end.min(receive_len))
				.ok_or(crate::Error::Overflow)?;
			let expected = receive.len();
			let received = lane.send_receive_bytes(send, peer, 3021, receive)?;
			if received != expected {
				return Err(crate::Error::Value("matching batch amplitude payload"));
			}
		}
		Ok(())
	}

	pub(super) fn read_indices(
		&mut self,
		state: &RoutingState<'_, '_, '_>,
		route: Route,
	) -> crate::Result<()> {
		self.indices.clear();
		self.values.clear();
		for packet in &self.received {
			if packet.index.checked_div(route.local) != Some(route.rank) {
				return Err(crate::Error::Value("matching batched read owner"));
			}
			self.indices.push(
				i64::try_from(
					packet
						.index
						.checked_rem(route.local)
						.ok_or(crate::Error::Overflow)?,
				)
				.map_err(|_| crate::Error::Overflow)?,
			);
			self.values
				.push(quest_sys::QuestComplex { re: 0.0, im: 0.0 });
		}
		if !self.indices.is_empty() {
			let values = std::mem::take(&mut self.values);
			self.values = state.read_indexed(&self.indices, values)?;
		}
		Ok(())
	}
	pub(super) fn write_indices(
		&mut self,
		state: &mut RoutingState<'_, '_, '_>,
		route: Route,
	) -> crate::Result<()> {
		self.indices.clear();
		self.values.clear();
		for packet in &self.received {
			if packet.index.checked_div(route.local) != Some(route.rank) {
				return Err(crate::Error::Value("matching batched write owner"));
			}
			self.indices.push(
				i64::try_from(
					packet
						.index
						.checked_rem(route.local)
						.ok_or(crate::Error::Overflow)?,
				)
				.map_err(|_| crate::Error::Overflow)?,
			);
			self.values.push(quest_sys::QuestComplex {
				re: packet.value.re,
				im: packet.value.im,
			});
		}
		if !self.indices.is_empty() {
			state.write_indexed(&self.indices, &self.values)?;
		}
		Ok(())
	}
}
