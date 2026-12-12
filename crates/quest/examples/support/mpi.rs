//! Test-side coordination over application messages, outside any collective step.
//!
//! Tests use these to synchronize file fixtures and to compute independent
//! references. They never stand in for the library's own agreements.
#![allow(
	dead_code,
	reason = "each integration test uses a subset of these helpers"
)]
use quest::collective::MpiCommunicator;

const TAG: i32 = 32_001;

const fn ring(comm: &MpiCommunicator<'_>, offset: i32) -> (i32, i32) {
	let size = comm.size();
	let rank = comm.rank();
	(
		rank.wrapping_add(offset).rem_euclid(size),
		rank.wrapping_sub(offset).rem_euclid(size),
	)
}

/// Every rank's `value`, indexed by rank.
pub fn gather(comm: &MpiCommunicator<'_>, value: u64) -> quest::Result<Vec<u64>> {
	let view = comm.threaded();
	let mut values = vec![0; usize::try_from(comm.size()).map_err(|_| quest::Error::Overflow)?];
	let own = usize::try_from(comm.rank()).map_err(|_| quest::Error::Overflow)?;
	if let Some(slot) = values.get_mut(own) {
		*slot = value;
	}
	for offset in 1..comm.size() {
		let (to, from) = ring(comm, offset);
		let mut received = [0; 8];
		view.send_receive(&value.to_le_bytes(), to, TAG, &mut received, from, TAG)?;
		if let Some(slot) =
			values.get_mut(usize::try_from(from).map_err(|_| quest::Error::Overflow)?)
		{
			*slot = u64::from_le_bytes(received);
		}
	}
	Ok(values)
}

/// Wait until every rank arrives.
pub fn barrier(comm: &MpiCommunicator<'_>) -> quest::Result<()> {
	gather(comm, 0).map(drop)
}

/// Whether `value` holds on every rank.
pub fn all(comm: &MpiCommunicator<'_>, value: bool) -> quest::Result<bool> {
	Ok(gather(comm, u64::from(value))?.iter().all(|&v| v == 1))
}

/// The maximum of `value` over every rank.
pub fn maximum(comm: &MpiCommunicator<'_>, value: usize) -> quest::Result<usize> {
	let values = gather(
		comm,
		u64::try_from(value).map_err(|_| quest::Error::Overflow)?,
	)?;
	usize::try_from(values.into_iter().max().unwrap_or(0)).map_err(|_| quest::Error::Overflow)
}

/// Copy `bytes` from `root` to every other rank.
pub fn broadcast(comm: &MpiCommunicator<'_>, root: i32, bytes: &mut [u8]) -> quest::Result<()> {
	let view = comm.threaded();
	if comm.rank() == root {
		for peer in (0..comm.size()).filter(|&peer| peer != root) {
			view.send(bytes, peer, TAG.wrapping_add(1))?;
		}
	} else {
		view.receive(bytes, root, TAG.wrapping_add(1))?;
	}
	Ok(())
}
