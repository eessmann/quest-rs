//! A publication owns its metadata and one reference to each shared allocation.
//! The ledger keeps an allocation key and pays for its payload until the final
//! reference is removed. Independent allocations never share an entry.
use super::{BudgetCategory, BudgetLease, BudgetLedger, LedgerState, lock};
use crate::{BoundRegion, Error, FusedRegion, Result};
use quest_language::{
	matrix::MatrixStorage,
	quantum::{DefinitionStorage, RetainedStorage},
};
use std::collections::BTreeMap;

// One full B-tree node per entry covers the initial sparse node and splits.
const fn index_bytes<K>() -> usize {
	size_of::<[(K, usize); 12]>().saturating_add(128)
}

fn bytes(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::StorageLimit)
}

impl BudgetLedger {
	// Reconstruction, independent replay and final publication each walk
	// the input graph. Include the ordered indices for occurrences, wire
	// hazards and edge reasons, in addition to graph metadata and payload
	// walk scratch. Shared matrices remain charged to their live owners.
	pub(crate) fn reserve_bound_check(
		&self,
		input: &BoundRegion,
		metadata: u64,
	) -> Result<BudgetLease> {
		let entries = input
			.instructions()
			.len()
			.saturating_add(input.dependencies().len())
			.saturating_add(input.binding_storage().len());
		let entries = u64::try_from(entries).map_err(|_| Error::WorkLimit)?;
		let work = entries
			.saturating_mul(64)
			.saturating_add(metadata.div_ceil(64))
			.saturating_add(
				u64::try_from(input.storage_walk_work()).map_err(|_| Error::WorkLimit)?,
			);
		let bytes = metadata
			.saturating_mul(3)
			.saturating_add(entries.saturating_mul(1024))
			.saturating_add(
				u64::try_from(input.storage_walk_bytes()).map_err(|_| Error::StorageLimit)?,
			);
		self.reserve(BudgetCategory::Verification, work, bytes)
	}

	pub(crate) fn admit_bound(&self, program: &BoundRegion, report: usize) -> Result<BudgetLease> {
		self.admit_program(
			program.storage_walk_bytes(),
			program.storage_walk_work(),
			report,
			|walk| program.retained_bytes_with(walk),
		)
	}

	pub(crate) fn admit_program(
		&self,
		walk_bytes: usize,
		walk_work: usize,
		report_bytes: usize,
		measure: impl FnOnce(&mut RetainedStorage) -> Result<usize>,
	) -> Result<BudgetLease> {
		self.publish_program(
			walk_bytes,
			walk_work,
			self.reserve(BudgetCategory::Candidate, 0, 0)?,
			|walk| {
				measure(walk)?
					.checked_add(report_bytes)
					.ok_or(Error::StorageLimit)
			},
		)
	}

	pub(crate) fn publish_bound(
		&self,
		program: &BoundRegion,
		storage: BudgetLease,
	) -> Result<BudgetLease> {
		self.publish_program(
			program.storage_walk_bytes(),
			program.storage_walk_work(),
			storage,
			|walk| program.retained_bytes_with(walk),
		)
	}

	pub(crate) fn publish_fused(
		&self,
		fused: &FusedRegion,
		storage: BudgetLease,
	) -> Result<BudgetLease> {
		self.publish_program(
			fused.storage_walk_bytes(),
			fused.storage_walk_work(),
			storage,
			|walk| fused.retained_bytes_with(walk),
		)
	}

	/// Convert already reserved construction buffers into publication storage.
	/// Both the new allocation and the one it might displace are still live.
	pub(crate) fn publish_program(
		&self,
		walk_bytes: usize,
		walk_work: usize,
		mut storage: BudgetLease,
		measure: impl FnOnce(&mut RetainedStorage) -> Result<usize>,
	) -> Result<BudgetLease> {
		let _scratch = self.reserve(
			BudgetCategory::Verification,
			u64::try_from(walk_work).map_err(|_| Error::WorkLimit)?,
			bytes(walk_bytes)?,
		)?;
		let mut walk = RetainedStorage::for_publication();
		let metadata = measure(&mut walk)?
			.checked_sub(walk.matrix_bytes())
			.ok_or(Error::StorageLimit)?;
		self.register(&mut storage, &walk, bytes(metadata)?)?;
		Ok(storage)
	}

	fn register(
		&self,
		owner: &mut BudgetLease,
		walk: &RetainedStorage,
		metadata: u64,
	) -> Result<()> {
		if !std::sync::Arc::ptr_eq(&self.state, &owner.state) || !owner.unindexed() {
			return Err(Error::InvalidId);
		}
		let count = walk
			.matrices()
			.len()
			.saturating_add(walk.definition_count());
		let mut state = lock(&self.state);
		// Bound both lookups, insertions and eventual removal before changing
		// the shared index. Every live handle pays for its own visits.
		let height = state
			.matrices
			.len()
			.saturating_add(state.definitions.len())
			.saturating_add(count)
			.checked_ilog2()
			.unwrap_or(0);
		let work = u64::try_from(count)
			.map_err(|_| Error::WorkLimit)?
			.saturating_mul(u64::from(height).saturating_add(2))
			.saturating_mul(4);
		state.reserve(self.limits, work, 0)?;
		let matrices = Charges::measure(
			&state.matrices,
			walk.matrices().cloned(),
			MatrixStorage::bytes,
		)?;
		let definitions = Charges::measure(
			&state.definitions,
			walk.definitions(),
			DefinitionStorage::bytes,
		)?;
		// The walk has already removed distinct matrices. Move the remaining
		// definition storage out of per-publication metadata as well.
		let private = metadata
			.checked_sub(bytes(definitions.payload)?)
			.ok_or(Error::StorageLimit)?;
		let extra = matrices
			.extra
			.checked_add(definitions.extra)
			.ok_or(Error::StorageLimit)?;
		let total = private
			.checked_add(bytes(extra)?)
			.ok_or(Error::StorageLimit)?;
		state.reserve(self.limits, 0, total.saturating_sub(owner.bytes))?;
		state.release(owner.bytes.saturating_sub(total));
		owner.bytes = total;
		owner
			.matrices
			.try_reserve_exact(walk.matrices().len())
			.map_err(|_| Error::StorageLimit)?;
		owner
			.definitions
			.try_reserve_exact(walk.definition_count())
			.map_err(|_| Error::StorageLimit)?;
		owner.matrices.extend(walk.matrices().cloned());
		owner.definitions.extend(walk.definitions());
		retain(&mut state.matrices, &owner.matrices);
		retain(&mut state.definitions, &owner.definitions);
		drop(state);
		owner.bytes = private;
		Ok(())
	}
}

struct Charges {
	payload: usize,
	extra: usize,
}

impl BudgetLease {
	/// What the owner retains by itself, including its own ledger entries
	/// even when another live trial happened to pay for them first.
	pub(crate) fn standalone_bytes(&self) -> Result<usize> {
		fn total<K>(private: usize, keys: &[K], size: fn(&K) -> usize) -> Result<usize> {
			keys.iter().try_fold(private, |bytes, key| {
				bytes
					.checked_add(size_of::<K>())
					.and_then(|n| n.checked_add(index_bytes::<K>()))
					.and_then(|n| n.checked_add(size(key)))
					.ok_or(Error::StorageLimit)
			})
		}
		let private = usize::try_from(self.bytes()).map_err(|_| Error::StorageLimit)?;
		let matrices = total(private, &self.matrices, MatrixStorage::bytes)?;
		total(matrices, &self.definitions, DefinitionStorage::bytes)
	}
}

impl Charges {
	fn measure<K: Ord>(
		index: &BTreeMap<K, usize>,
		keys: impl Iterator<Item = K>,
		size: fn(&K) -> usize,
	) -> Result<Self> {
		let mut charges = Self {
			payload: 0,
			extra: 0,
		};
		for key in keys {
			let payload = size(&key);
			charges.payload = charges
				.payload
				.checked_add(payload)
				.ok_or(Error::StorageLimit)?;
			charges.extra = charges
				.extra
				.checked_add(size_of::<K>())
				.ok_or(Error::StorageLimit)?;
			if !index.contains_key(&key) {
				charges.extra = charges
					.extra
					.checked_add(index_bytes::<K>())
					.and_then(|n| n.checked_add(payload))
					.ok_or(Error::StorageLimit)?;
			}
		}
		Ok(charges)
	}
}

fn retain<K: Clone + Ord>(index: &mut BTreeMap<K, usize>, keys: &[K]) {
	for key in keys {
		let refs = index.entry(key.clone()).or_default();
		// Each owner already paid for its handle under the 256 MiB limit.
		*refs = refs.saturating_add(1);
	}
}

fn refund<K: Ord>(index: &mut BTreeMap<K, usize>, keys: &[K], size: fn(&K) -> usize) -> u64 {
	let mut total = size_of_val(keys);
	for key in keys {
		if let Some(refs) = index.get_mut(key) {
			*refs = refs.saturating_sub(1);
			if *refs == 0 {
				index.remove(key);
				if index.is_empty() {
					*index = BTreeMap::default();
				}
				total = total
					.saturating_add(index_bytes::<K>())
					.saturating_add(size(key));
			}
		}
	}
	u64::try_from(total).unwrap_or(u64::MAX)
}

impl LedgerState {
	pub(super) fn release_allocations(&mut self, owner: &BudgetLease) {
		let matrices = refund(&mut self.matrices, &owner.matrices, MatrixStorage::bytes);
		let definitions = refund(
			&mut self.definitions,
			&owner.definitions,
			DefinitionStorage::bytes,
		);
		self.release(matrices.saturating_add(definitions));
	}
}
