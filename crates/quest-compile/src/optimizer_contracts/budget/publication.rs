//! A publication owns its metadata and one reference to each matrix allocation.
//! The ledger keeps an allocation key and pays for its payload until the final
//! reference is removed. Independent allocations never share an entry.
use super::{BudgetCategory, BudgetLease, BudgetLedger, LedgerState, lock};
use crate::{BoundRegion, Error, Result};
use quest_language::quantum::{MatrixStorage, RetainedStorage};

// One full B-tree node per entry covers the initial sparse node and splits.
const INDEX_BYTES: usize = 12 * size_of::<(MatrixStorage, usize)>() + 128;
const HANDLE_BYTES: usize = size_of::<MatrixStorage>();

fn bytes(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::StorageLimit)
}

impl BudgetLedger {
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
		let _scratch = self.reserve(
			BudgetCategory::Verification,
			u64::try_from(walk_work).map_err(|_| Error::WorkLimit)?,
			bytes(walk_bytes)?,
		)?;
		let mut walk = RetainedStorage::default();
		let metadata = measure(&mut walk)?
			.checked_sub(walk.matrix_bytes())
			.and_then(|n| n.checked_add(report_bytes))
			.ok_or(Error::StorageLimit)?;
		let mut lease = self.reserve(BudgetCategory::Candidate, 0, bytes(metadata)?)?;
		self.register(&mut lease, &walk)?;
		Ok(lease)
	}

	fn register(&self, owner: &mut BudgetLease, walk: &RetainedStorage) -> Result<()> {
		let count = walk.matrices().len();
		let mut state = lock(&self.state);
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
		state.reserve(self.limits, 0, bytes(extra)?)?;
		if owner.matrices.try_reserve_exact(count).is_err() {
			state.release(bytes(extra)?);
			return Err(Error::StorageLimit);
		}
		for key in walk.matrices() {
			let refs = state.matrices.entry(key.clone()).or_default();
			// Each owner already paid at least HANDLE_BYTES under the 256 MiB limit.
			*refs = refs.saturating_add(1);
			owner.matrices.push(key.clone());
		}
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
						self.matrices = Default::default();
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
