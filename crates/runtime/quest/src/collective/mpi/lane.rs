//! The exchange lane and the thread-shareable application message view.
use super::Coordination;
use crate::collective::{Operation, Sequence, step::Transport};
use crate::{Error, Result};
use ::mpi::{
	collective::SystemOperation,
	topology::SimpleCommunicator,
	traits::{Communicator, CommunicatorCollectives, Destination, Equivalence, Root, Source},
};

/// Hand-written communication for one collective step, on a context of its own.
///
/// Only [`Step::exchange`](crate::collective::Step::exchange) and the native
/// [`Effect`](crate::collective::Effect) hand one out. Every rank of the step's
/// communicator must follow the same exchange protocol.
pub struct MpiCollectiveLane<'c> {
	coordination: Coordination<'c>,
	operation: Operation,
	sequence: Sequence,
}

impl<'c> MpiCollectiveLane<'c> {
	pub(crate) const fn new(
		coordination: Coordination<'c>,
		(operation, sequence): (Operation, Sequence),
	) -> Self {
		Self {
			coordination,
			operation,
			sequence,
		}
	}
	fn abort(&self, cause: impl std::fmt::Display) -> ! {
		crate::collective::step::abort_job(
			Transport::Mpi(self.coordination),
			self.operation,
			self.sequence,
			cause,
		)
	}
	const fn view(&self) -> MpiThreadView<'c> {
		MpiThreadView::new(self.coordination.transport)
	}
	/// This rank's index in the step's communicator.
	#[must_use]
	pub const fn rank(&self) -> usize {
		self.coordination.rank
	}
	/// The step's communicator size.
	#[must_use]
	pub const fn ranks(&self) -> usize {
		self.coordination.ranks
	}
	/// Count participating ranks sharing this node before independent
	/// groups split. Even excluded ranks take part in this exchange.
	pub(crate) fn node_participants(&self, included: bool) -> Result<usize> {
		let world = self.coordination.transport.communicator();
		let node = super::communicator::fatal_errors(world.split_shared(world.rank()))?;
		let mut count = 0_i32;
		node.all_reduce_into(&i32::from(included), &mut count, SystemOperation::sum());
		usize::try_from(count).map_err(|_| Error::Overflow)
	}
	/// Send bounded data on the step's private transport context.
	///
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before sending.
	pub fn send_bytes(&mut self, data: &[u8], destination: i32, tag: i32) -> Result<()> {
		self.view().send(data, destination, tag)
	}
	/// Receive bounded data on the step's private transport context.
	///
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before receiving.
	pub fn receive_bytes(&mut self, data: &mut [u8], source: i32, tag: i32) -> Result<usize> {
		self.view().receive(data, source, tag)
	}
	/// Exchange bounded buffers with one peer.
	///
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before communicating.
	pub fn send_receive_bytes(
		&mut self,
		send: &[u8],
		peer: i32,
		tag: i32,
		receive: &mut [u8],
	) -> Result<usize> {
		self.view()
			.send_receive(send, peer, tag, receive, peer, tag)
	}
	/// Collectively admit reciprocal byte exchanges, then transfer bounded frames.
	///
	/// Every rank of the step's communicator must call in the same order. Peers must
	/// select each other (self is allowed), use the same tag, and provide exactly
	/// matching send/receive lengths. The two directions may differ in length,
	/// including zero. Logical slices may exceed `i32::MAX` bytes; each native
	/// message contains at most `i32::MAX` bytes. No payload is allocated.
	///
	/// Metadata validation uses constant scratch space and one broadcast per rank.
	/// Invalid metadata returns an error on every rank without changing receive
	/// buffers. An unexpected count after transport starts is a job abort.
	///
	/// # Errors
	/// Invalid or non-reciprocal metadata, on every rank.
	pub fn send_receive_bytes_chunked(
		&mut self,
		send: &[u8],
		peer: i32,
		tag: i32,
		receive: &mut [u8],
	) -> Result<usize> {
		let frame_bytes = usize::try_from(i32::MAX).map_err(|_| Error::Overflow)?;
		self.exchange_byte_frames(send, peer, tag, receive, frame_bytes)
	}

	pub(crate) fn exchange_byte_frames(
		&mut self,
		send: &[u8],
		peer: i32,
		tag: i32,
		receive: &mut [u8],
		frame_bytes: usize,
	) -> Result<usize> {
		let communicator = self.coordination.agreements.communicator();
		let send_count = i64::try_from(send.len());
		let receive_count = i64::try_from(receive.len());
		let frame = i64::try_from(frame_bytes);
		let valid = self.view().validate(0, peer, tag).is_ok()
			&& send_count.is_ok()
			&& receive_count.is_ok()
			&& frame_bytes > 0
			&& i32::try_from(frame_bytes).is_ok();
		if !all(communicator, valid) {
			return Err(Error::Value(
				"invalid chunked MPI peer, tag, length or frame bound",
			));
		}
		let (Ok(send_count), Ok(receive_count), Ok(frame)) = (send_count, receive_count, frame)
		else {
			self.abort("chunked exchange metadata changed after validation")
		};
		let rank = communicator.rank();
		let metadata = [
			i64::from(peer),
			i64::from(tag),
			send_count,
			receive_count,
			frame,
		];
		let mut reciprocal = true;
		for origin in 0..communicator.size() {
			let mut announced = metadata;
			communicator
				.process_at_rank(origin)
				.broadcast_into(&mut announced);
			if origin == peer {
				reciprocal = announced
					== [
						i64::from(rank),
						metadata[1],
						metadata[3],
						metadata[2],
						metadata[4],
					];
			}
		}
		if !all(communicator, reciprocal) {
			return Err(Error::Value(
				"chunked MPI peers, tags or reciprocal lengths disagree",
			));
		}
		let total = send.len().max(receive.len());
		let mut start = 0;
		while start < total {
			let end = start
				.checked_add(frame_bytes)
				.unwrap_or_else(|| self.abort("chunked exchange frame overflow"))
				.min(total);
			let outgoing = send
				.get(start.min(send.len())..end.min(send.len()))
				.unwrap_or_else(|| self.abort("chunked exchange send frame"));
			let receive_len = receive.len();
			let incoming = receive
				.get_mut(start.min(receive_len)..end.min(receive_len))
				.unwrap_or_else(|| self.abort("chunked exchange receive frame"));
			let expected = incoming.len();
			let received = self
				.send_receive_bytes(outgoing, peer, tag, incoming)
				.unwrap_or_else(|error| self.abort(error));
			if received != expected {
				self.abort("a chunked exchange frame arrived with an unexpected count");
			}
			start = end;
		}
		Ok(receive.len())
	}

	/// Broadcast bytes from `root`.
	///
	/// One reduction first checks that every rank passed the same root and length.
	/// A mismatch, or a root outside the communicator, is a job abort: a broadcast
	/// with mismatched arguments would hang or corrupt memory.
	pub fn broadcast_bytes(&mut self, root: i32, data: &mut [u8]) {
		let communicator = self.coordination.agreements.communicator();
		let length = i64::try_from(data.len()).unwrap_or(i64::MAX);
		let root_word = i64::from(root);
		let local = [
			root_word,
			length,
			root_word.saturating_neg(),
			length.saturating_neg(),
		];
		let mut maximum = [0_i64; 4];
		communicator.all_reduce_into(&local[..], &mut maximum[..], SystemOperation::max());
		let [root_high, length_high, root_neg_high, length_neg_high] = maximum;
		if root_high != root_neg_high.saturating_neg()
			|| length_high != length_neg_high.saturating_neg()
		{
			self.abort(format!(
				"lane broadcast mismatch: this rank passed root {root} and {} bytes; \
				 ranks passed roots {}..={root_high} and lengths {}..={length_high}",
				data.len(),
				root_neg_high.saturating_neg(),
				length_neg_high.saturating_neg(),
			));
		}
		if root < 0 || root >= communicator.size() || i32::try_from(data.len()).is_err() {
			self.abort(format!(
				"lane broadcast root {root} or length {} is out of range",
				data.len()
			));
		}
		communicator.process_at_rank(root).broadcast_into(data);
	}
}

/// Whether `value` holds on every rank: one `MPI_MIN` all-reduce, inside an exchange.
fn all(communicator: &SimpleCommunicator, value: bool) -> bool {
	let mut result = 0_i32;
	communicator.all_reduce_into(&i32::from(value), &mut result, SystemOperation::min());
	result != 0
}

/// Borrowed rsmpi application message view; cannot free communicators or finalize MPI.
/// Tags use MPI's portable guaranteed range `0..=32767`. Byte counts fit `i32`.
///
/// Only an admitted `MPI_THREAD_MULTIPLE` runtime's owners construct this view, so
/// it may cross threads. Its methods expose synchronous messages only, never
/// communicator mutation or destruction.
#[derive(Clone, Copy)]
pub struct MpiThreadView<'communicator> {
	shared: quest_sys::mpi::ThreadShared<'communicator>,
}

impl<'communicator> MpiThreadView<'communicator> {
	pub(crate) const fn new(shared: quest_sys::mpi::ThreadShared<'communicator>) -> Self {
		Self { shared }
	}
	const fn communicator(self) -> &'communicator SimpleCommunicator {
		self.shared.communicator()
	}
}

impl MpiThreadView<'_> {
	fn validate(self, count: usize, peer: i32, tag: i32) -> Result<()> {
		if i32::try_from(count).is_err()
			|| peer < 0
			|| peer >= self.communicator().size()
			|| !(0..=32767).contains(&tag)
		{
			return Err(Error::Value(
				"MPI element count, peer or portable tag is out of range",
			));
		}
		Ok(())
	}
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before sending.
	pub fn send(self, data: &[u8], destination: i32, tag: i32) -> Result<()> {
		self.send_typed(data, destination, tag)
	}
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before receiving.
	pub fn receive(self, data: &mut [u8], source: i32, tag: i32) -> Result<usize> {
		self.receive_typed(data, source, tag)
			.map(|status| status.count)
	}
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before communicating.
	pub fn send_receive(
		self,
		send: &[u8],
		destination: i32,
		send_tag: i32,
		receive: &mut [u8],
		source: i32,
		receive_tag: i32,
	) -> Result<usize> {
		self.send_receive_typed(send, destination, send_tag, receive, source, receive_tag)
			.map(|status| status.count)
	}

	/// Send a typed slice using rsmpi's datatype equivalence contract.
	///
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before sending.
	pub fn send_typed<T: Equivalence>(self, data: &[T], destination: i32, tag: i32) -> Result<()> {
		self.validate(data.len(), destination, tag)?;
		self.communicator()
			.process_at_rank(destination)
			.send_with_tag(data, tag);
		Ok(())
	}

	/// Receive a typed slice and snapshot rsmpi's status while MPI is live.
	///
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before receiving.
	pub fn receive_typed<T: Equivalence>(
		self,
		data: &mut [T],
		source: i32,
		tag: i32,
	) -> Result<MpiMessageStatus> {
		self.validate(data.len(), source, tag)?;
		let status = self
			.communicator()
			.process_at_rank(source)
			.receive_into_with_tag(data, tag);
		message_status::<T>(status)
	}

	/// Exchange typed slices without transferring any rsmpi handle ownership.
	///
	/// # Errors
	/// Rejects an out-of-range peer, tag or count before communicating.
	pub fn send_receive_typed<T: Equivalence>(
		self,
		send: &[T],
		destination: i32,
		send_tag: i32,
		receive: &mut [T],
		source: i32,
		receive_tag: i32,
	) -> Result<MpiMessageStatus> {
		self.validate(send.len(), destination, send_tag)?;
		self.validate(receive.len(), source, receive_tag)?;
		let status = ::mpi::point_to_point::send_receive_into_with_tags(
			send,
			&self.communicator().process_at_rank(destination),
			send_tag,
			receive,
			&self.communicator().process_at_rank(source),
			receive_tag,
		);
		message_status::<T>(status)
	}
}

/// Pure receive-status snapshot. Counting uses the message's rsmpi datatype while
/// the borrowed runtime is live, so retaining this value cannot issue native MPI
/// calls after finalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MpiMessageStatus {
	pub source_rank: i32,
	pub tag: i32,
	pub count: usize,
}

fn message_status<T: Equivalence>(
	status: ::mpi::point_to_point::Status,
) -> Result<MpiMessageStatus> {
	let count = status.count(T::equivalent_datatype());
	Ok(MpiMessageStatus {
		source_rank: status.source_rank(),
		tag: status.tag(),
		count: usize::try_from(count).map_err(|_| Error::Overflow)?,
	})
}

#[cfg(test)]
mod chunked_tests {
	use crate::collective::{MpiCommunicator, MpiRuntime, Operation};
	use googletest::prelude::*;

	const fn pattern(rank: i32, offset: usize) -> u8 {
		offset.to_le_bytes()[0]
			.wrapping_mul(17)
			.wrapping_add(rank.to_le_bytes()[0].wrapping_mul(31))
	}

	fn exercise(comm: &MpiCommunicator<'_>) -> googletest::Result<()> {
		let rank = comm.rank();
		let peer = rank ^ 1;
		let size = comm.size();
		let outcome: crate::Result<std::result::Result<(), String>> =
			comm.step(Operation::Run, &[], |step| {
				let checked = step.exchange(|lane| {
					Ok::<_, crate::Error>(
						(|| -> googletest::Result<()> {
							let different_pair_lengths = if rank < 2 { (0, 0) } else { (19, 5) };
							for (even, odd) in
								[(19, 5), (0, 20), (20, 0), (0, 0), different_pair_lengths]
							{
								let (send_len, receive_len) = if rank % 2 == 0 {
									(even, odd)
								} else {
									(odd, even)
								};
								let send: Vec<_> =
									(0..send_len).map(|i| pattern(rank, i)).collect();
								let mut receive = vec![255; receive_len];
								verify_that!(
									lane.exchange_byte_frames(&send, peer, 107, &mut receive, 7)?,
									eq(receive_len)
								)?;
								verify_that!(
									receive
										.iter()
										.enumerate()
										.all(|(i, &b)| b == pattern(peer, i)),
									eq(true)
								)?;
							}
							let mut receive = [255; 5];
							for fault in 0..6 {
								let selected_peer = if rank == 0 && fault == 0 {
									size
								} else if rank == 0 && fault == 1 {
									rank
								} else {
									peer
								};
								let tag = if rank == 0 && fault == 2 { 108 } else { 107 };
								let send: &[u8] = if rank == 0 && fault == 3 {
									&[1; 4]
								} else {
									&[1; 5]
								};
								let limit = if rank == 0 && fault == 4 {
									0
								} else if rank == 0 && fault == 5 {
									6
								} else {
									7
								};
								verify_that!(
									lane.exchange_byte_frames(
										send,
										selected_peer,
										tag,
										&mut receive,
										limit
									)
									.is_err(),
									eq(true)
								)?;
								verify_that!(receive, eq([255; 5]))?;
							}
							verify_that!(
								lane.exchange_byte_frames(&[9; 5], rank, 109, &mut receive, 3)?,
								eq(5)
							)?;
							verify_that!(receive, eq([9; 5]))?;
							Ok(())
						})()
						.map_err(|failure| failure.to_string()),
					)
				})?;
				step.commit(checked, |checked, _| Ok(checked))
			});
		match outcome? {
			Ok(()) => Ok(()),
			Err(failure) => fail!("{failure}"),
		}
	}

	#[gtest]
	fn chunked_exchange_admits_peers_and_preserves_tails() -> googletest::Result<()> {
		const NAME: &str = "collective::mpi::lane::chunked_tests::chunked_exchange_admits_peers_and_preserves_tails";
		if std::env::var("QUEST_CHUNKED_MPI_TEST").as_deref() != Ok(NAME) {
			let output =
				quest_test_support::mpi::MpiTest::new(4, std::time::Duration::from_secs(60))?
					.args(["--exact", NAME, "--nocapture", "--test-threads=1"])
					.env("QUEST_CHUNKED_MPI_TEST", NAME)
					.output()?;
			verify_that!(
				!output.status.timed_out && output.status.success(),
				eq(true)
			)?;
			return Ok(());
		}
		let runtime = MpiRuntime::initialize()?;
		let world = runtime.world()?;
		quest_test_support::mpi::assert_rank_count(world.size())?;
		exercise(&world)?;
		let subgroup = world.split_power_of_two(2)?;
		exercise(&subgroup)?;
		Ok(())
	}
}
