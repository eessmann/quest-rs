//! Collective publication of producer-owned matching buckets and manifest.
use super::{PersistenceError, PersistenceLimits, RECEIPT_BYTES, Result, common, reserve};
use crate::{
	Error,
	collective::{MpiCommunicator, Operation},
	qsvt::matching::preprocess::ProducedMatching,
};
use quest_qsvt::matching::CyclicPartition;
use quest_qsvt_io::sharded_matching::{MatchingBucketReceipt, MatchingManifest, write_bucket};
use std::path::Path;

/// Publish producer-owned buckets, then a common manifest after every owner succeeds.
/// Files are never replaced. Failed publication can leave unpublished owner buckets.
/// # Errors
/// Rejects incompatible bucket ownership, failed owners, or IO/work/storage/wire budgets.
#[allow(
	clippy::too_many_lines,
	reason = "Linear collective publication protocol keeps owner agreements beside IO stages"
)]
pub fn publish_produced(
	communicator: &MpiCommunicator<'_>,
	produced: &ProducedMatching,
	directory: impl AsRef<Path>,
	manifest_path: impl AsRef<Path>,
	buckets: usize,
	limits: PersistenceLimits,
) -> Result<MatchingManifest> {
	communicator.step(Operation::PublishMatching, &[], |step| {
		let (rank, parts) = (step.rank(), step.ranks());
		let header = produced.shard().header();
		header.validate()?;
		if produced.shard().partition() != CyclicPartition::new(rank, parts)?
			|| !buckets.is_power_of_two()
			|| buckets.checked_rem(parts) != Some(0)
			|| buckets > limits.io.max_buckets
		{
			return Err(PersistenceError::Collective("bucket/producer ownership"));
		}
		common(step, header, parts, buckets, limits)?;
		let metadata = buckets
			.checked_mul(
				size_of::<MatchingBucketReceipt>()
					.checked_add(64)
					.ok_or(Error::Overflow)?,
			)
			.and_then(|n| n.checked_mul(2))
			.ok_or(Error::Overflow)?;
		// Each owned bucket scans the shard's sorted records once.
		let work = produced
			.shard()
			.records()
			.len()
			.checked_mul(buckets.checked_div(parts).ok_or(Error::Overflow)?)
			.ok_or(Error::Overflow)?;
		let produced_bytes = produced.retained_bytes()?;
		if metadata
			.checked_add(produced_bytes)
			.and_then(|n| n.checked_add(limits.io.max_buffer_bytes))
			.is_none_or(|n| n > limits.max_bytes)
			|| metadata > limits.io.max_manifest_bytes
			|| work > limits.max_work
			|| buckets
				.checked_mul(RECEIPT_BYTES)
				.and_then(|n| n.checked_mul(parts.saturating_sub(1)))
				.is_none_or(|n| n > limits.max_communication_bytes)
		{
			return Err(PersistenceError::Collective("publication resource budget"));
		}
		let local = (|| -> Result<Vec<MatchingBucketReceipt>> {
			let mut receipts = reserve(buckets.checked_div(parts).ok_or(Error::Overflow)?)?;
			for bucket in (rank..buckets).step_by(parts) {
				receipts.push(write_bucket(
					directory.as_ref(),
					produced.shard(),
					CyclicPartition::new(bucket, buckets)?,
					limits.io,
				)?);
			}
			Ok(receipts)
		})();
		let local = local?;
		let mut receipts = reserve(buckets)?;
		// Every owner's receipts reach every rank: one exchange.
		step.exchange(|lane| -> Result<()> {
			for bucket in 0..buckets {
				let owner = bucket.checked_rem(parts).ok_or(Error::Overflow)?;
				let mut packet = [0; RECEIPT_BYTES];
				if rank == owner {
					let receipt = local
						.get(bucket.checked_div(parts).ok_or(Error::Overflow)?)
						.ok_or(PersistenceError::Collective("missing owner receipt"))?;
					for (bytes, word) in packet
						.as_chunks_mut::<8>()
						.0
						.iter_mut()
						.zip(receipt.to_words()?)
					{
						*bytes = word.to_le_bytes();
					}
				}
				lane.broadcast_bytes(
					i32::try_from(owner).map_err(|_| Error::Overflow)?,
					&mut packet,
				);
				let mut words = [0; 12];
				for (word, bytes) in words.iter_mut().zip(packet.as_chunks::<8>().0) {
					*word = u64::from_le_bytes(*bytes);
				}
				receipts.push(MatchingBucketReceipt::from_words(words)?);
			}
			Ok(())
		})?;
		let manifest = MatchingManifest::new(header, receipts, limits.io)?;
		// Rank 0 publishes; its result is carried on the final agreement.
		if rank == 0 {
			manifest.publish(manifest_path.as_ref(), limits.io)?;
		}
		step.commit(manifest, |manifest, _| Ok(manifest))
	})
}
