//! A publication owns its metadata and one reference to each matrix allocation.
//! The ledger keeps an allocation key and pays for its payload until the final
//! reference is removed. Independent allocations never share an entry.
use super::{BudgetCategory, BudgetLease, BudgetLedger, LedgerState, lock};
use crate::{BoundRegion, Error, FusedRegion, Result};
use quest_language::{matrix::MatrixStorage, quantum::RetainedStorage};

// One full B-tree node per entry covers the initial sparse node and splits.
const INDEX_BYTES: usize = 12 * size_of::<(MatrixStorage, usize)>() + 128;
const HANDLE_BYTES: usize = size_of::<MatrixStorage>();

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
		let mut walk = RetainedStorage::default();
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
		if !std::sync::Arc::ptr_eq(&self.state, &owner.state) || !owner.matrices.is_empty() {
			return Err(Error::InvalidId);
		}
		let count = walk.matrices().len();
		let mut state = lock(&self.state);
		// Bound both lookups, insertions and eventual removal before changing
		// the shared index. Every live handle pays for its own visits.
		let height = state
			.matrices
			.len()
			.saturating_add(count)
			.checked_ilog2()
			.unwrap_or(0);
		let work = u64::try_from(count)
			.map_err(|_| Error::WorkLimit)?
			.saturating_mul(u64::from(height).saturating_add(2))
			.saturating_mul(4);
		state.reserve(self.limits, work, 0)?;
		let handles = count.checked_mul(HANDLE_BYTES).ok_or(Error::StorageLimit)?;
		let extra = walk.matrices().try_fold(handles, |sum, key| {
			if state.matrices.contains_key(key) {
				Ok(sum)
			} else {
				sum.checked_add(INDEX_BYTES)
					.and_then(|n| n.checked_add(key.bytes()))
					.ok_or(Error::StorageLimit)
			}
		})?;
		let total = metadata
			.checked_add(bytes(extra)?)
			.ok_or(Error::StorageLimit)?;
		state.reserve(self.limits, 0, total.saturating_sub(owner.bytes))?;
		state.release(owner.bytes.saturating_sub(total));
		owner.bytes = total;
		owner
			.matrices
			.try_reserve_exact(count)
			.map_err(|_| Error::StorageLimit)?;
		for key in walk.matrices() {
			let refs = state.matrices.entry(key.clone()).or_default();
			// Each owner already paid at least HANDLE_BYTES under the 256 MiB limit.
			*refs = refs.saturating_add(1);
			owner.matrices.push(key.clone());
		}
		drop(state);
		owner.bytes = metadata;
		Ok(())
	}
}

impl LedgerState {
	pub(super) fn release_matrices(&mut self, handles: &mut Vec<MatrixStorage>) {
		for key in handles.drain(..) {
			let mut refund = HANDLE_BYTES;
			if let Some(refs) = self.matrices.get_mut(&key) {
				*refs = refs.saturating_sub(1);
				if *refs == 0 {
					self.matrices.remove(&key);
					if self.matrices.is_empty() {
						self.matrices = std::collections::BTreeMap::default();
					}
					refund = refund
						.saturating_add(INDEX_BYTES)
						.saturating_add(key.bytes());
				}
			}
			self.release(u64::try_from(refund).unwrap_or(u64::MAX));
		}
	}
}
