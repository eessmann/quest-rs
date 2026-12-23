//! Per-request work and storage reservations.
use crate::{Error, Result};
use std::sync::{
	Arc,
	atomic::{AtomicU64, Ordering},
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetUsage {
	pub work: u64,
	pub retained_bytes: u64,
}

#[derive(Debug, Default)]
struct LedgerState {
	work: AtomicU64,
	bytes: AtomicU64,
}

/// Clones share cumulative work and concurrent retained-byte admission.
#[derive(Debug, Clone)]
pub struct BudgetLedger {
	limits: OptimizationLimits,
	state: Arc<LedgerState>,
}
impl BudgetLedger {
	#[must_use]
	pub fn new(limits: OptimizationLimits) -> Self {
		Self {
			limits,
			state: Arc::new(LedgerState::default()),
		}
	}
	#[must_use]
	pub fn usage(&self) -> BudgetUsage {
		BudgetUsage {
			work: self.state.work.load(Ordering::Acquire),
			retained_bytes: self.state.bytes.load(Ordering::Acquire),
		}
	}
	/// Reserve retained bytes before work. Failed work admission releases bytes.
	/// Work remains spent after a successful reservation, even if its lease drops.
	/// # Errors
	/// Rejects either shared ceiling before publishing an allowance.
	pub fn reserve(&self, category: BudgetCategory, work: u64, bytes: u64) -> Result<BudgetLease> {
		self.state
			.bytes
			.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
				old.checked_add(bytes)
					.filter(|next| *next <= self.limits.max_bytes)
			})
			.map_err(|_| Error::Budget("optimizer retained bytes"))?;
		if self
			.state
			.work
			.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
				old.checked_add(work)
					.filter(|next| *next <= self.limits.max_work)
			})
			.is_err()
		{
			self.state.bytes.fetch_sub(bytes, Ordering::AcqRel);
			return Err(Error::Budget("optimizer work"));
		}
		Ok(BudgetLease {
			category,
			bytes,
			state: Arc::clone(&self.state),
		})
	}
	pub(crate) fn reserve_work_allowance(&self, maximum: u64) -> Result<WorkAllowance> {
		self.state
			.work
			.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
				old.checked_add(maximum)
					.filter(|next| *next <= self.limits.max_work)
			})
			.map_err(|_| Error::Budget("optimizer work"))?;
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
				.ok_or(Error::Budget("optimizer work"))?,
			self.limits
				.max_bytes
				.checked_sub(usage.retained_bytes)
				.ok_or(Error::Budget("optimizer retained bytes"))?,
		))
	}
}

/// Failure conservatively spends its full reservation; only successful
/// admission can refund a measured unused portion.
pub struct WorkAllowance {
	reserved: u64,
	state: Arc<LedgerState>,
}
impl WorkAllowance {
	pub(crate) fn commit(self, actual: u64) -> Result<()> {
		let refund = self
			.reserved
			.checked_sub(actual)
			.ok_or(Error::Budget("optimizer work"))?;
		self.state.work.fetch_sub(refund, Ordering::AcqRel);
		Ok(())
	}
}
/// RAII allowance for candidate, proof, frontier, provenance, or worker storage.
#[derive(Debug)]
pub struct BudgetLease {
	category: BudgetCategory,
	bytes: u64,
	state: Arc<LedgerState>,
}
impl BudgetLease {
	pub(crate) fn shrink(&mut self, bytes: u64) -> Result<()> {
		let refund = self
			.bytes
			.checked_sub(bytes)
			.ok_or(Error::Budget("optimizer lease shrink"))?;
		self.state.bytes.fetch_sub(refund, Ordering::AcqRel);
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
		self.state.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
	}
}
