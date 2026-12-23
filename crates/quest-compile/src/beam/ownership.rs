//! Candidate ownership, retained budget leases, and evidence identity.
#[cfg(feature = "workers")]
use super::{ApproxHistory, Arc, ExactHistory, RBig};
use super::{
	BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, Error, PassClaim, QuantumRegion,
	Result, ScopedClaim, TargetForecast,
};

pub(super) fn reserve_adapter(bound: &BoundRegion, ledger: &BudgetLedger) -> Result<BudgetLease> {
	let _walk = ledger.reserve(
		BudgetCategory::Verification,
		u64::try_from(bound.storage_walk_work()).map_err(|_| Error::WorkLimit)?,
		u64::try_from(bound.storage_walk_bytes()).map_err(|_| Error::StorageLimit)?,
	)?;
	let count = bound.instructions().len();
	let bytes = bound
		.retained_bytes()?
		.checked_sub(bound.matrix_bytes())
		.and_then(|n| n.checked_mul(4))
		.and_then(|n| n.checked_add(count.checked_mul(1024)?))
		.ok_or(Error::StorageLimit)?;
	let work = count.checked_mul(8192).ok_or(Error::WorkLimit)?;
	ledger.reserve(
		BudgetCategory::Verification,
		u64::try_from(work).map_err(|_| Error::WorkLimit)?,
		u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
	)
}

/// A pool entry, room for vector growth and sorting, and parameter pairs.
pub(super) fn frontier(program: &QuantumRegion, ledger: &BudgetLedger) -> Result<BudgetLease> {
	let extra = program
		.parameter_storage()
		.len()
		.checked_mul(32)
		.and_then(|n| n.checked_add(const { 4 * size_of::<Candidate>() + 128 }))
		.ok_or(Error::StorageLimit)?;
	ledger.admit_program(
		program.storage_walk_bytes(),
		program.storage_walk_work(),
		extra,
		|walk| program.retained_bytes_with(walk),
	)
}

pub(super) fn reserve_candidate(
	program: &QuantumRegion,
	ledger: &BudgetLedger,
) -> Result<BudgetLease> {
	let _walk = ledger.reserve(
		BudgetCategory::Verification,
		u64::try_from(program.storage_walk_work()).map_err(|_| Error::WorkLimit)?,
		u64::try_from(program.storage_walk_bytes()).map_err(|_| Error::StorageLimit)?,
	)?;
	// Clone, replacement, binding and retained metadata plus the generator's
	// bounded output growth and two-sided elimination tables.
	let width = program.num_qubits().min(64);
	let bytes = program
		.retained_bytes()?
		.checked_sub(program.matrix_bytes())
		.and_then(|n| n.checked_mul(4))
		.and_then(|n| {
			n.checked_add(
				program
					.schedule()
					.len()
					.checked_add(64)?
					.checked_mul(2048)?,
			)
		})
		.and_then(|n| n.checked_add(width.checked_pow(2)?.checked_mul(128)?))
		.and_then(|n| n.checked_add(program.storage_walk_bytes()))
		.ok_or(Error::StorageLimit)?;
	ledger.reserve(
		BudgetCategory::Candidate,
		0,
		u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
	)
}

/// A candidate may keep its pre-terminal form for expansion. Only the
/// selected executable survives the pool. Proof histories own their leases.
#[derive(Default)]
pub(super) struct CandidateStorage {
	pub(super) publication: Vec<BudgetLease>,
	pub(super) _frontier: Option<BudgetLease>,
	pub(super) _prefix: Option<BudgetLease>,
}

pub(super) struct Candidate {
	pub(super) source: Box<QuantumRegion>,
	pub(super) bound: BoundRegion,
	pub(super) score: TargetForecast,
	pub(super) terminal_bound: Option<BoundRegion>,
	/// The accepted generator and its parent before optional terminal treatment.
	pub(super) parent: Option<(usize, PassClaim)>,
	pub(super) terminal_claim: ScopedClaim,
	pub(super) storage: CandidateStorage,
	pub(super) expanded: bool,
	pub(super) bound_only: bool,
	#[cfg(feature = "workers")]
	pub(super) exact_history: Option<Arc<ExactHistory>>,
	#[cfg(feature = "workers")]
	pub(super) approx_history: Option<Arc<ApproxHistory>>,
	#[cfg(feature = "workers")]
	pub(super) error_bound: Option<RBig>,
}

#[cfg(feature = "workers")]
pub(super) fn same_history<T>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
	match (left, right) {
		(None, None) => true,
		(Some(left), Some(right)) => Arc::ptr_eq(left, right),
		_ => false,
	}
}

#[cfg(feature = "workers")]
pub(super) fn same_evidence(left: &Candidate, right: &Candidate) -> bool {
	same_history(left.exact_history.as_ref(), right.exact_history.as_ref())
		&& same_history(left.approx_history.as_ref(), right.approx_history.as_ref())
		&& left.error_bound == right.error_bound
}

#[cfg(not(feature = "workers"))]
pub(super) const fn same_evidence(_left: &Candidate, _right: &Candidate) -> bool {
	true
}
