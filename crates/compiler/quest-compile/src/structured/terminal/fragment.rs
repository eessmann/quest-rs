//! Keep finite matrices live until the new SSA and oracle bank are admitted.
use super::{Result, count};
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, FusedRegion, MatrixPolicy, Operation, OracleFragment,
};

pub(super) fn freeze(
	fused: FusedRegion,
	mut lease: BudgetLease,
	gates: usize,
	wires: usize,
	ledger: &BudgetLedger,
	storage: &mut BudgetLease,
) -> Result<(OracleFragment, BudgetLease)> {
	// Reserve the new oracle region, its slots and arguments, the operation
	// slice and the rewrite witness before moving the finite instructions.
	let metadata = wires
		.saturating_mul(2048)
		.saturating_add(gates.saturating_mul(1024));
	ledger.extend(storage, count(metadata)?)?;
	ledger.reserve(
		BudgetCategory::Candidate,
		count(gates.saturating_mul(128))?,
		0,
	)?;
	// Oracle admission validates each occurrence, using a single Gram matrix at a time.
	let (work, gram) = fused
		.instructions()
		.iter()
		.fold((0usize, 0usize), |(work, peak), item| {
			match item.operation() {
				Operation::Numerical { matrix, .. } => (
					work.saturating_add(matrix.dimension().saturating_pow(3).saturating_mul(16)),
					peak.max(matrix.bytes()),
				),
				_ => (work, peak),
			}
		});
	// Recheck the standalone operation list against its own wire interface.
	// One operand set overlaps the index of distinct live matrix allocations.
	let work = work
		.saturating_add(fused.storage_walk_work())
		.saturating_add(gates.saturating_mul(wires).saturating_mul(32));
	let operand_scratch = wires.saturating_mul(384);
	let scratch = gram.max(fused.storage_walk_bytes().saturating_add(operand_scratch));
	let _validation =
		ledger.reserve(BudgetCategory::Verification, count(work)?, count(scratch)?)?;
	let limits = fused.limits();
	let oracle = OracleFragment::from_operations(
		wires,
		fused.into_operations(),
		limits,
		1e-10,
		MatrixPolicy::default(),
	)?;
	// Discard finite metadata now. Its allocation keys stay live until the
	// structured publication takes ownership or this transaction rolls back.
	lease.shrink(0)?;
	Ok((oracle, lease))
}
