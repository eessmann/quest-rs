//! Per-request work and storage reservations.
mod publication;
use crate::{Error, Result};
use quest_language::{matrix::MatrixStorage, quantum::DefinitionStorage};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Hard ceilings shared by every stage of one optimizer request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptimizationLimits {
	max_work: u64,
	max_bytes: u64,
}
impl Default for OptimizationLimits {
	fn default() -> Self {
		Self {
			max_work: 10_000_000,
			max_bytes: 256 * 1024 * 1024,
		}
	}
}
impl OptimizationLimits {
	/// # Errors
	/// Rejects zero limits and limits above the fixed task-wide ceilings.
	pub fn new(max_work: u64, max_bytes: u64) -> Result<Self> {
		let hard = Self::default();
		if max_work == 0 || max_bytes == 0 || max_work > hard.max_work || max_bytes > hard.max_bytes
		{
			return Err(Error::Budget("optimizer limits"));
		}
		Ok(Self {
			max_work,
			max_bytes,
		})
	}
	#[must_use]
	pub const fn max_work(self) -> u64 {
		self.max_work
	}
	#[must_use]
	pub const fn max_bytes(self) -> u64 {
		self.max_bytes
	}
}

/// Every retained allowance contributes to the same byte ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetCategory {
	Candidate,
	Verification,
	Frontier,
	Provenance,
	Worker,
}

/// Cumulative work, greatest simultaneous byte reservation and current live bytes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BudgetUsage {
	pub work: u64,
	pub peak_bytes: u64,
	pub retained_bytes: u64,
}

#[derive(Debug, Default)]
struct LedgerState {
	usage: BudgetUsage,
	matrices: BTreeMap<MatrixStorage, usize>,
	definitions: BTreeMap<DefinitionStorage, usize>,
}

impl LedgerState {
	fn reserve(&mut self, limits: OptimizationLimits, work: u64, bytes: u64) -> Result<()> {
		let retained = self
			.usage
			.retained_bytes
			.checked_add(bytes)
			.filter(|&n| n <= limits.max_bytes)
			.ok_or(Error::StorageLimit)?;
		self.usage.work = self
			.usage
			.work
			.checked_add(work)
			.filter(|&n| n <= limits.max_work)
			.ok_or(Error::WorkLimit)?;
		self.usage.retained_bytes = retained;
		self.usage.peak_bytes = self.usage.peak_bytes.max(retained);
		Ok(())
	}

	const fn release(&mut self, bytes: u64) {
		self.usage.retained_bytes = self.usage.retained_bytes.saturating_sub(bytes);
	}
}

type SharedState = Arc<Mutex<LedgerState>>;

fn lock(state: &SharedState) -> MutexGuard<'_, LedgerState> {
	state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Clones share cumulative work and concurrent retained-byte admission.
#[derive(Debug, Clone)]
pub struct BudgetLedger {
	limits: OptimizationLimits,
	state: SharedState,
}
impl BudgetLedger {
	#[must_use]
	pub fn new(limits: OptimizationLimits) -> Self {
		Self {
			limits,
			state: SharedState::default(),
		}
	}
	#[must_use]
	pub fn usage(&self) -> BudgetUsage {
		lock(&self.state).usage
	}

	/// Atomically admit work and live storage. A failed reservation changes neither.
	/// Work remains spent after a successful reservation, even if its lease drops.
	/// # Errors
	/// Rejects either shared ceiling before publishing an allowance.
	pub fn reserve(&self, category: BudgetCategory, work: u64, bytes: u64) -> Result<BudgetLease> {
		lock(&self.state).reserve(self.limits, work, bytes)?;
		Ok(BudgetLease {
			category,
			bytes,
			matrices: Vec::new(),
			definitions: Vec::new(),
			state: Arc::clone(&self.state),
		})
	}
	/// Grow an existing reservation before extending a live allocation.
	pub(crate) fn extend(&self, lease: &mut BudgetLease, bytes: u64) -> Result<()> {
		if !Arc::ptr_eq(&self.state, &lease.state) {
			return Err(Error::InvalidId);
		}
		let total = lease.bytes.checked_add(bytes).ok_or(Error::StorageLimit)?;
		lock(&self.state).reserve(self.limits, 0, bytes)?;
		lease.bytes = total;
		Ok(())
	}
	pub(crate) fn charge_work(&self, work: u64) -> Result<()> {
		lock(&self.state).reserve(self.limits, work, 0)
	}
	/// Narrow the local work ceiling to the shared request. A failed pass
	/// spends its reservation. A successful pass reports the work it used.
	pub(crate) fn pass_work(&self, limit: usize) -> Result<(usize, WorkAllowance)> {
		let (remaining, _) = self.remaining()?;
		let maximum = remaining.min(u64::try_from(limit).map_err(|_| Error::WorkLimit)?);
		if maximum == 0 {
			return Err(Error::WorkLimit);
		}
		Ok((
			usize::try_from(maximum).map_err(|_| Error::WorkLimit)?,
			self.reserve_work_allowance(maximum)?,
		))
	}
	pub(crate) fn reserve_work_allowance(&self, maximum: u64) -> Result<WorkAllowance> {
		self.charge_work(maximum)?;
		Ok(WorkAllowance {
			reserved: maximum,
			state: Arc::clone(&self.state),
		})
	}
	pub(crate) fn remaining(&self) -> Result<(u64, u64)> {
		let usage = self.usage();
		Ok((
			self.limits
				.max_work
				.checked_sub(usage.work)
				.ok_or(Error::WorkLimit)?,
			self.limits
				.max_bytes
				.checked_sub(usage.retained_bytes)
				.ok_or(Error::StorageLimit)?,
		))
	}
}

/// Failure conservatively spends its full reservation; only successful
/// admission can refund a measured unused portion.
pub struct WorkAllowance {
	reserved: u64,
	state: SharedState,
}
impl WorkAllowance {
	pub(crate) fn commit(self, actual: u64) -> Result<()> {
		let refund = self.reserved.checked_sub(actual).ok_or(Error::WorkLimit)?;
		let mut state = lock(&self.state);
		state.usage.work = state.usage.work.saturating_sub(refund);
		drop(state);
		Ok(())
	}
}
/// RAII allowance for candidate, proof, frontier, provenance, or worker storage.
#[derive(Debug)]
pub struct BudgetLease {
	category: BudgetCategory,
	bytes: u64,
	matrices: Vec<MatrixStorage>,
	definitions: Vec<DefinitionStorage>,
	state: SharedState,
}
impl BudgetLease {
	const fn unindexed(&self) -> bool {
		self.matrices.is_empty() && self.definitions.is_empty()
	}

	/// Transfer an unindexed reservation without a release and reacquisition gap.
	pub(crate) fn absorb(&mut self, mut other: Self) -> Result<()> {
		if !Arc::ptr_eq(&self.state, &other.state) || !other.unindexed() {
			return Err(Error::InvalidId);
		}
		self.bytes = self
			.bytes
			.checked_add(other.bytes)
			.ok_or(Error::StorageLimit)?;
		other.bytes = 0;
		Ok(())
	}
	pub(crate) fn shrink(&mut self, bytes: u64) -> Result<()> {
		let refund = self.bytes.checked_sub(bytes).ok_or(Error::StorageLimit)?;
		lock(&self.state).release(refund);
		self.bytes = bytes;
		Ok(())
	}
	#[must_use]
	pub const fn category(&self) -> BudgetCategory {
		self.category
	}
	#[must_use]
	pub const fn bytes(&self) -> u64 {
		self.bytes
	}
}
impl Drop for BudgetLease {
	fn drop(&mut self) {
		let mut state = lock(&self.state);
		state.release(self.bytes);
		state.release_allocations(self);
	}
}
