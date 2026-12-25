//! Collective restart, verification and reverse-closure admission of matching buckets.
use super::reverse::build_reverse;
use super::{
	Data, LoadedMatching, PersistenceError, PersistenceLimits, Result, common, loading, reserve,
	retained,
};
use crate::{
	Error,
	collective::{MpiCommunicator, Operation},
	qsvt::matching::collective::reduce_coverage,
};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::{CyclicPartition, MatchingShard};
use quest_qsvt_io::sharded_matching::MatchingManifest;
use std::{path::Path, sync::Arc};

/// Load owned buckets and verify source records and permutation closure.
///
/// The reverse directory that proves closure is dropped before this returns.
/// All metadata and owner failures reject collectively before any native state mutation.
/// # Errors
/// Rejects incompatible rank counts, missing/malformed resources and explicit budgets.
/// Common limits and initial payload admission precede manifest IO; actual source
/// capacities are agreed before bucket reads or reverse routing. HDF5 metadata,
/// allocator overhead and temporary rejected allocations are outside the payload cap.
#[allow(
	clippy::too_many_lines,
	reason = "Linear collective restart protocol keeps owner agreements beside IO stages"
)]
pub fn load_matching(
	communicator: &MpiCommunicator<'_>,
	manifest_path: impl AsRef<Path>,
	directory: impl AsRef<Path>,
	limits: PersistenceLimits,
) -> Result<LoadedMatching> {
	let started = std::time::Instant::now();
	communicator.step(Operation::LoadMatching, &[], |step| {
		let mut statistics = super::LoadStatistics::default();
		let (rank, parts) = (step.rank(), step.ranks());
		loading::start(step, rank, parts, limits)?;
		let manifest = MatchingManifest::open(manifest_path, limits.io)?;
		let header = manifest.header()?;
		common(step, header, parts, manifest.buckets().len(), limits)?;
		step.require_equal(&manifest.semantic_sha256());
		let mut count = 0usize;
		for bucket in manifest.owned_buckets(rank, parts)? {
			count = count
				.checked_add(
					manifest
						.buckets()
						.get(bucket)
						.ok_or(Error::Overflow)?
						.records,
				)
				.ok_or(Error::Overflow)?;
		}
		let logarithm = usize::try_from(count.max(1).ilog2()).map_err(|_| Error::Overflow)?;
		let work = header
			.record_count
			.checked_mul(
				logarithm
					.checked_mul(4)
					.and_then(|n| n.checked_add(parts.checked_mul(32)?))
					.and_then(|n| n.checked_add(128))
					.and_then(|n| {
						n.checked_add(quest_qsvt::matching::record_fingerprint_work(7).ok()?)
					})
					.ok_or(Error::Overflow)?,
			)
			.and_then(|n| n.checked_add(limits.io.max_manifest_bytes))
			.and_then(|n| n.checked_add(parts.checked_mul(512)?.checked_add(4096)?))
			.ok_or(Error::Overflow)?;
		if work > limits.max_work {
			return Err(PersistenceError::Collective("restart preparation work"));
		}
		if count > limits.max_local_records || count > header.record_count {
			return Err(PersistenceError::Collective("restart local storage"));
		}
		loading::admit(count, count, limits)?;
		let mut records = reserve(count)?;
		loading::admit(records.capacity(), count, limits)?;
		statistics.manifest_and_admission = started.elapsed();
		let phase = std::time::Instant::now();
		for bucket in manifest.owned_buckets(rank, parts)? {
			let input = manifest.open_bucket(directory.as_ref(), bucket, limits.io)?;
			input.visit_records(false, |chunk| {
				if chunk.len() > count.saturating_sub(records.len()) {
					return Err(quest_qsvt_io::Error::Budget("restart record coverage"));
				}
				records.extend_from_slice(chunk);
				Ok(())
			})?;
		}
		// Header ranges, rank ownership, order, duplicates and counts, once.
		// Admission sorts in place, so the admitted capacity is kept.
		let record_capacity = records.capacity();
		let shard = MatchingShard::from_parts(
			header,
			CyclicPartition::new(rank, parts)?,
			records,
			NumericalPolicy {
				max_bytes: limits.max_bytes,
			},
		)?;
		let own = shard.coverage().map_err(|_| Error::Overflow)?;
		let total = step.exchange(|lane| reduce_coverage(lane, shard.partition(), own))?;
		total
			.check(header)
			.map_err(|_| PersistenceError::Collective("restart payload integrity"))?;
		statistics.read_validate = phase.elapsed();
		let phase = std::time::Instant::now();
		let (reverse, reverse_broadcasts) = build_reverse(step, &shard, record_capacity, limits)?;
		statistics.reverse_directory = phase.elapsed();
		statistics.reverse_broadcasts = reverse_broadcasts;
		statistics.local_records = shard.records().len();
		statistics.local_reverse_records = reverse.len();
		statistics.local_record_capacity = record_capacity;
		statistics.local_reverse_capacity = reverse.capacity();
		loading::admit(record_capacity, reverse.capacity(), limits)?;
		drop(reverse);
		let common_bytes = step.agree_max(retained(record_capacity)?)?;
		let mut data = Data {
			shard,
			manifest_identity: manifest.semantic_sha256(),
			common_bytes,
			load_statistics: statistics,
		};
		data.load_statistics.total = started.elapsed();
		step.commit(data, |data, _| {
			Ok(LoadedMatching {
				data: Arc::new(data),
			})
		})
	})
}
