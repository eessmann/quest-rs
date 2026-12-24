//! Point-to-point packet helpers, coverage reduction and remote scalar access.
use crate::qsvt::matching::staging::RoutingState;
use crate::{Complex64, collective::MpiCollectiveLane};
use quest_qsvt::matching::{CyclicPartition, RecordCoverage};

pub(super) fn transfer(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	sender: usize,
	receiver: usize,
	packet: &mut [u8],
) -> crate::Result<()> {
	if sender == receiver {
		return Ok(());
	}
	if rank == sender {
		lane.send_bytes(
			packet,
			i32::try_from(receiver).map_err(|_| crate::Error::Overflow)?,
			3010,
		)?;
	} else if rank == receiver {
		let payload_length = lane.receive_bytes(
			packet,
			i32::try_from(sender).map_err(|_| crate::Error::Overflow)?,
			3010,
		)?;
		if payload_length != packet.len() {
			return Err(crate::Error::Value("matching packet length"));
		}
	}
	Ok(())
}
pub(super) fn put(packet: &mut [u8], index: usize, value: u64) -> crate::Result<()> {
	let start = index.checked_mul(8).ok_or(crate::Error::Overflow)?;
	packet
		.get_mut(start..start.checked_add(8).ok_or(crate::Error::Overflow)?)
		.ok_or(crate::Error::Value("matching packet field"))?
		.copy_from_slice(&value.to_le_bytes());
	Ok(())
}
pub(in crate::qsvt::matching) fn get(packet: &[u8], index: usize) -> crate::Result<u64> {
	let start = index.checked_mul(8).ok_or(crate::Error::Overflow)?;
	let field = packet
		.get(start..start.checked_add(8).ok_or(crate::Error::Overflow)?)
		.ok_or(crate::Error::Value("matching packet field"))?;
	Ok(u64::from_le_bytes(field.try_into().map_err(|_| {
		crate::Error::Value("matching packet field")
	})?))
}
/// The sum of every rank's record coverage: one broadcast per rank, inside an
/// exchange. Native preparation and persisted loading share this reduction.
pub fn reduce_coverage(
	lane: &mut MpiCollectiveLane<'_>,
	partition: CyclicPartition,
	own: RecordCoverage,
) -> crate::Result<RecordCoverage> {
	let mut total = RecordCoverage::default();
	for peer in 0..partition.count() {
		let mut packet = [0u8; 16];
		put(
			&mut packet,
			0,
			u64::try_from(own.count).map_err(|_| crate::Error::Overflow)?,
		)?;
		put(&mut packet, 1, own.digest)?;
		lane.broadcast_bytes(
			i32::try_from(peer).map_err(|_| crate::Error::Overflow)?,
			&mut packet,
		);
		total = total
			.combine(RecordCoverage {
				count: usize::try_from(get(&packet, 0)?).map_err(|_| crate::Error::Overflow)?,
				digest: get(&packet, 1)?,
			})
			.map_err(|_| crate::Error::Overflow)?;
	}
	Ok(total)
}

// The processor sends an index only to its actual state owner. Other ranks
// receive an empty request. No rank learns the other owners' coefficient data.
pub(super) fn remote_read(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	parts: usize,
	processor: usize,
	local: usize,
	state: &RoutingState<'_, '_, '_>,
	index: Option<usize>,
) -> crate::Result<Complex64> {
	let mut result = Complex64::new(0.0, 0.0);
	for peer in 0..parts {
		let mut request = [0xffu8; 8];
		if rank == processor {
			let index = index.ok_or(crate::Error::Value("missing matching read index"))?;
			if index.checked_div(local) == Some(peer) {
				request = u64::try_from(index)
					.map_err(|_| crate::Error::Overflow)?
					.to_le_bytes();
			}
		}
		transfer(lane, rank, processor, peer, &mut request)?;
		let mut response = [0u8; 16];
		let active = (rank == processor || rank == peer) && u64::from_le_bytes(request) != u64::MAX;
		if rank == peer && active {
			let position =
				usize::try_from(u64::from_le_bytes(request)).map_err(|_| crate::Error::Overflow)?;
			if position.checked_div(local) != Some(peer) {
				return Err(crate::Error::Value("matching read outside owner"));
			}
			let value =
				state.read_local(position.checked_rem(local).ok_or(crate::Error::Overflow)?)?;
			put(&mut response, 0, value.re.to_bits())?;
			put(&mut response, 1, value.im.to_bits())?;
		}
		if active {
			transfer(lane, rank, peer, processor, &mut response)?;
		}
		if rank == processor && active {
			result = Complex64::new(
				f64::from_bits(get(&response, 0)?),
				f64::from_bits(get(&response, 1)?),
			);
		}
	}
	Ok(result)
}
pub(super) fn remote_write(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	parts: usize,
	processor: usize,
	local: usize,
	state: &mut RoutingState<'_, '_, '_>,
	output: Option<(usize, Complex64)>,
) -> crate::Result<()> {
	for peer in 0..parts {
		let mut packet = [0u8; 24];
		put(&mut packet, 0, u64::MAX)?;
		if rank == processor {
			let (index, value) =
				output.ok_or(crate::Error::Value("missing matching write value"))?;
			if index.checked_div(local) == Some(peer) {
				put(
					&mut packet,
					0,
					u64::try_from(index).map_err(|_| crate::Error::Overflow)?,
				)?;
				put(&mut packet, 1, value.re.to_bits())?;
				put(&mut packet, 2, value.im.to_bits())?;
			}
		}
		transfer(lane, rank, processor, peer, &mut packet)?;
		if rank == peer && get(&packet, 0)? != u64::MAX {
			let index = usize::try_from(get(&packet, 0)?).map_err(|_| crate::Error::Overflow)?;
			if index.checked_div(local) != Some(peer) {
				return Err(crate::Error::Value("matching write outside owner"));
			}
			let value = Complex64::new(
				f64::from_bits(get(&packet, 1)?),
				f64::from_bits(get(&packet, 2)?),
			);
			state.write_local(
				index.checked_rem(local).ok_or(crate::Error::Overflow)?,
				value,
			)?;
		}
	}
	Ok(())
}
