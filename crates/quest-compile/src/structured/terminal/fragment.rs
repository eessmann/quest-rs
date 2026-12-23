//! Keep finite matrices live until the new SSA and oracle bank are admitted.
use super::{Result, count};
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, MatrixPolicy, Operation, OracleFragment,
	TerminalOutcome,
};

pub(super) fn freeze(
	candidate: TerminalOutcome,
	gates: usize,
	wires: usize,
	ledger: &BudgetLedger,
	storage: &mut BudgetLease,
	allowances: &mut Vec<BudgetLease>,
) -> Result<OracleFragment> {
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
	let (work, gram) =
		candidate
			.program()
			.instructions()
			.iter()
			.fold((0usize, 0usize), |(work, peak), item| {
				match item.operation() {
					Operation::Numerical { matrix, .. } => (
						work.saturating_add(
							matrix.dimension().saturating_pow(3).saturating_mul(16),
						),
						peak.max(matrix.bytes()),
					),
					_ => (work, peak),
				}
			});
	let _validation = ledger.reserve(BudgetCategory::Verification, count(work)?, count(gram)?)?;
	let (program, mut leases) = candidate.into_parts();
	let oracle = OracleFragment::from_program(program, 1e-10, MatrixPolicy::default())?;
	// Discard finite metadata now. Its allocation keys stay live until the
	// structured publication takes ownership or this transaction rolls back.
	for lease in &mut leases {
		lease.shrink(0)?;
	}
	allowances.extend(leases);
	Ok(oracle)
}
