//! Collective publication and restart of immutable matching shards.
//!
//! Each participant retains only its source-owned columns. Logical bucket
//! ownership can change with communicator size.
mod load;
mod loading;
mod preparation;
mod publish;
mod reverse;

pub use load::load_matching;
pub use loading::LoadStatistics;
pub use preparation::{PersistedPreparationLimits, PersistedPreparationResources};
pub use publish::publish_produced;

use super::matching::preprocess::ReverseRecord;
use crate::{
	Error,
	collective::{MpiCommunicator, Step},
};
use quest_qsvt::matching::{FrozenMatchingRecord, MatchingHeader, MatchingShard};
use quest_qsvt_io::sharded_matching::ShardIoLimits;
use std::sync::Arc;

type LoadStep<'s, 'comm> = Step<'s, MpiCommunicator<'comm>>;

/// Typed persistence and collective admission failure; MPI corruption is fatal.
#[derive(Debug, thiserror::Error)]
pub enum PersistenceError {
	#[error(transparent)]
	Runtime(#[from] crate::Error),
	#[error(transparent)]
	Model(#[from] quest_qsvt::Error),
	#[error(transparent)]
	Io(#[from] quest_qsvt_io::Error),
	#[error("collective matching persistence rejected: {0}")]
	Collective(&'static str),
}
/// A collective step's rejection arrives through the runtime error it belongs to.
impl From<crate::collective::Rejection> for PersistenceError {
	fn from(rejection: crate::collective::Rejection) -> Self {
		Self::Runtime(rejection.into())
	}
}
pub type Result<T> = std::result::Result<T, PersistenceError>;
/// Wire size of one bucket receipt: its twelve words.
const RECEIPT_BYTES: usize = 96;
/// Local storage, IO, work and transport admission for publishing and loading.
#[derive(Clone, Copy, Debug)]
pub struct PersistenceLimits {
	pub io: ShardIoLimits,
	pub max_local_records: usize,
	/// Loading: simultaneous explicit Rust payload envelope, including declared
	/// manifest/chunk allowances, actual record/reverse capacities and fixed bookkeeping.
	/// Returned overcapacity is rejected before downstream work, but may exist
	/// temporarily; this is not an allocator quota or an HDF5/MPI/RSS bound.
	/// Publication has its separate producer/storage admission.
	pub max_bytes: usize,
	pub max_work: usize,
	pub max_communication_bytes: usize,
}
impl Default for PersistenceLimits {
	fn default() -> Self {
		Self {
			io: ShardIoLimits::default(),
			max_local_records: 1_048_576,
			max_bytes: 268_435_456,
			max_work: 268_435_456,
			max_communication_bytes: 1_073_741_824,
		}
	}
}
fn word(n: usize) -> Result<u64> {
	Ok(u64::try_from(n).map_err(|_| Error::Overflow)?)
}
fn index(n: u64) -> Result<usize> {
	Ok(usize::try_from(n).map_err(|_| Error::Overflow)?)
}
fn common(
	step: &mut LoadStep<'_, '_>,
	header: MatchingHeader,
	parts: usize,
	buckets: usize,
	limits: PersistenceLimits,
) -> Result<()> {
	header.validate()?;
	for value in header.to_words()? {
		step.require_equal(&value.to_le_bytes());
	}
	for value in [
		parts,
		buckets,
		limits.max_local_records,
		limits.max_bytes,
		limits.max_communication_bytes,
		limits.io.chunk_records,
		limits.io.max_buffer_bytes,
		limits.io.max_manifest_bytes,
		limits.io.max_buckets,
		limits.io.max_records,
		limits.max_work,
	] {
		step.require_equal(&word(value)?.to_le_bytes());
	}
	step.require_equal(&limits.io.max_file_bytes.to_le_bytes());
	Ok(())
}

fn retained(records: usize) -> Result<usize> {
	Ok(records
		.checked_mul(size_of::<FrozenMatchingRecord>())
		.and_then(|n| n.checked_add(4096))
		.ok_or(Error::Overflow)?)
}
fn reserve<T>(count: usize) -> Result<Vec<T>> {
	let mut values = Vec::new();
	values
		.try_reserve_exact(count)
		.map_err(|_| Error::Allocation)?;
	Ok(values)
}

#[derive(Debug)]
struct Data {
	shard: MatchingShard,
	manifest_identity: [u8; 32],
	common_bytes: usize,
	load_statistics: LoadStatistics,
}
/// This rank's verified matching shard.
///
/// Loading checks coefficients, frozen angles, integrity and permutation closure.
/// It reaches native execution only through [`Self::into_prepared_matching`], which
/// requires unique ownership on every rank. Clones share immutable data, and
/// replacing the source files cannot alter it.
#[derive(Clone, Debug)]
pub struct LoadedMatching {
	data: Arc<Data>,
}
impl LoadedMatching {
	/// Rank-local loading observations; see [`LoadStatistics`] for their scope.
	#[must_use]
	pub fn load_statistics(&self) -> LoadStatistics {
		self.data.load_statistics
	}
	#[must_use]
	pub fn header(&self) -> MatchingHeader {
		self.data.shard.header()
	}
	/// This rank's verified shard; native preparation moves it rather than copying.
	#[must_use]
	pub fn shard(&self) -> &MatchingShard {
		&self.data.shard
	}
	#[must_use]
	pub fn retained_bytes(&self) -> usize {
		self.data.common_bytes
	}
}
