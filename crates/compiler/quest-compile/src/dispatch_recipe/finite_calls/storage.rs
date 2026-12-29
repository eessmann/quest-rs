//! A publication holds the checked call, including the actuals, across trials.
use super::{BoundInvocation, CompileLimits, inspect, ledger};
use crate::{
	Angle, BoundGate, BudgetLease, BudgetLedger, BudgetUsage, Error, Gate, MatrixPolicy, Numerical,
	OptimizationLimits, QuantumRegionBuilder, Routine,
};
use googletest::prelude::*;

// Bound this fixture's one history, one exact leaf, one matrix and its
// capture bank. The caller pays for its own inline site on every lease.
const WORK: usize = 64;
const SCRATCH: usize = 32 * 1024;

fn admit(
	budget: &BudgetLedger,
	site: &BoundInvocation,
	limits: CompileLimits,
) -> crate::Result<BudgetLease> {
	budget.admit_program(SCRATCH, WORK, size_of::<BoundInvocation>(), |walk| {
		Ok(site.retain(walk, limits)?.0)
	})
}

fn pair(first: &BoundInvocation, other: &BoundInvocation, reverse: bool) -> Result<BudgetUsage> {
	let limits = CompileLimits::default();
	let budget = ledger();
	let a = admit(&budget, first, limits)?;
	let one = budget.usage().retained_bytes;
	let b = admit(&budget, other, limits)?;
	let both = budget.usage();
	let (early, last) = if reverse { (b, a) } else { (a, b) };
	drop(early);
	verify_eq!(budget.usage().retained_bytes, one)?;
	drop(last);
	verify_eq!(budget.usage().retained_bytes, 0)?;
	verify_eq!(budget.usage().work, both.work)?;
	Ok(both)
}

#[gtest]
fn live_publications_keep_distinct_actuals_and_release_the_last_owner_in_either_order() -> Result<()>
{
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(b.parameter("theta")?)?;
	b.gate(Gate::Rz(theta), &[b.qubit(0)?], &[])?;
	b.numerical(BoundGate::X.matrix(policy)?, &[b.qubit(0)?], &[])?;
	let root = Routine::<Numerical>::from_region(&b.finish()?, 0., policy, limits)?;
	let mut caller = QuantumRegionBuilder::new(1, 0)?;
	let parameter = caller.parameter("p")?;
	let p = Angle::parameter(parameter)?;
	let wire = [caller.qubit(0)?];
	let region = caller.finish()?;
	let bind = |arg| {
		inspect::bind(
			&region,
			root.clone(),
			&wire,
			&[],
			&[arg],
			&[(parameter, 0.)],
		)
	};
	let first = bind(p.clone())?;
	let rebound = inspect::rebind(&region, first.symbolic(), &[(parameter, -0.)])?;
	let shared = bind(p)?;
	let independent = bind(Angle::parameter(parameter)?)?;
	verify_ne!(first, rebound)?;
	verify_eq!(first, independent)?;
	for reverse in [false, true] {
		let alias = pair(&first, &first.clone(), reverse)?;
		let changed = pair(&first, &rebound, reverse)?;
		let same_expression = pair(&first, &shared, reverse)?;
		let distinct = pair(&first, &independent, reverse)?;
		verify_lt!(alias.retained_bytes, changed.retained_bytes)?;
		verify_lt!(changed.retained_bytes, same_expression.retained_bytes)?;
		verify_lt!(same_expression.retained_bytes, distinct.retained_bytes)?;
	}
	check_failures(&first, &independent)
}

fn check_failures(first: &BoundInvocation, candidate: &BoundInvocation) -> Result<()> {
	let both = pair(first, candidate, false)?;
	let limits = CompileLimits::default();
	for (work, bytes, fits) in [
		(both.work, both.peak_bytes, true),
		(both.work.checked_sub(1).or_fail()?, both.peak_bytes, false),
		(both.work, both.peak_bytes.checked_sub(1).or_fail()?, false),
	] {
		let budget = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		let winner = admit(&budget, first, limits)?;
		let before = budget.usage();
		let outcome = admit(&budget, candidate, limits);
		verify_eq!(outcome.is_ok(), fits)?;
		drop(outcome);
		let after = budget.usage();
		verify_eq!(after.retained_bytes, before.retained_bytes)?;
		verify_gt!(after.work, before.work)?;
		verify_ge!(after.peak_bytes, before.peak_bytes)?;
		drop(winner);
		verify_eq!(budget.usage().retained_bytes, 0)?;
		verify_eq!(budget.usage().work, after.work)?;
	}

	// Exhaust the inner walk after the outer scratch reservation. Its
	// successful debit survives a failed trial and a successful retry.
	let budget = ledger();
	let winner = admit(&budget, first, limits)?;
	let before = budget.usage();
	let (_, left) = candidate.retain(
		&mut quest_language::quantum::RetainedStorage::for_publication(),
		limits,
	)?;
	let short = CompileLimits {
		nodes: limits
			.nodes
			.checked_sub(left.nodes)
			.and_then(|n| n.checked_sub(1))
			.or_fail()?,
		..limits
	};
	verify_true!(matches!(
		admit(&budget, candidate, short),
		Err(Error::WorkLimit)
	))?;
	let failed = budget.usage();
	verify_eq!(failed.retained_bytes, before.retained_bytes)?;
	let spent = u64::try_from(WORK)?;
	verify_eq!(failed.work, before.work.checked_add(spent).or_fail()?)?;
	let retried = admit(&budget, candidate, limits)?;
	verify_eq!(budget.usage().retained_bytes, both.retained_bytes)?;
	verify_eq!(budget.usage().work, both.work.checked_add(spent).or_fail()?)?;
	drop(winner);
	verify_eq!(budget.usage().retained_bytes, before.retained_bytes)?;
	drop(retried);
	verify_eq!(budget.usage().retained_bytes, 0)?;

	// If even the scratch reservation fails, the trial spends nothing.
	let work = failed.work.checked_sub(1).or_fail()?;
	let tiny = BudgetLedger::new(OptimizationLimits::new(work, both.peak_bytes)?);
	let winner = admit(&tiny, first, limits)?;
	let before = tiny.usage();
	verify_true!(matches!(
		admit(&tiny, candidate, limits),
		Err(Error::WorkLimit)
	))?;
	verify_eq!(tiny.usage(), before)?;
	drop(winner);
	verify_eq!(tiny.usage().retained_bytes, 0)
}
