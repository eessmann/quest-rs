//! Compare forecasts and account for terminal treatment under a shared budget.
use super::{
	ApproximationMode, BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, CostComparison,
	CostProfile, Error, OptimizationOptions, OptimizationTarget, Result, ScopedClaim, StopReason,
	TargetForecast, TerminalOptions, TerminalStatus,
};
pub(super) const fn budget_stop(error: Error) -> Result<StopReason> {
	match error {
		Error::StorageLimit => Ok(StopReason::StorageLimit),
		Error::WorkLimit | Error::Budget(_) => Ok(StopReason::WorkLimit),
		error => Err(error),
	}
}

pub(super) const fn terminal_stop(status: TerminalStatus) -> StopReason {
	match status {
		TerminalStatus::WorkLimit => StopReason::WorkLimit,
		TerminalStatus::StorageLimit => StopReason::StorageLimit,
		TerminalStatus::Complete => StopReason::Complete,
		TerminalStatus::Unscorable => StopReason::Unscorable,
	}
}

pub(super) const fn forecast_stop(error: Error) -> Result<StopReason> {
	match error {
		Error::Unsupported(_) => Ok(StopReason::Unscorable),
		error => budget_stop(error),
	}
}

pub(super) fn precedes(
	a: &TargetForecast,
	b: &TargetForecast,
	target: &OptimizationTarget,
	ledger: &BudgetLedger,
	unscorable: &mut usize,
) -> Result<bool> {
	let _work = ledger.reserve(BudgetCategory::Verification, 4096, 0)?;
	match target.compare_in_search(a, b, ledger)? {
		CostComparison::Better => Ok(true),
		CostComparison::Unscorable => {
			*unscorable = unscorable
				.checked_add(1)
				.ok_or(Error::Budget("beam comparisons"))?;
			Ok(false)
		}
		CostComparison::Equal | CostComparison::Worse => Ok(false),
	}
}

pub(super) type ScoredPublication = (
	TargetForecast,
	Option<BoundRegion>,
	ScopedClaim,
	Vec<BudgetLease>,
	TerminalStatus,
);

pub(super) fn score_candidate(
	bound: &BoundRegion,
	config: &OptimizationOptions,
	ledger: &BudgetLedger,
) -> Result<ScoredPublication> {
	let unchanged = ScopedClaim::unchanged(crate::OptimizerSnapshot::Bound(bound.snapshot_id()));
	if !matches!(config.target().profile(), CostProfile::NativeV2(_))
		|| matches!(config.approximation(), ApproximationMode::Global(_))
	{
		return Ok((
			config.target().forecast_bound(bound, ledger)?,
			None,
			unchanged,
			Vec::new(),
			TerminalStatus::Complete,
		));
	}
	let result = crate::optimize::TerminalSearch::run(
		bound,
		TerminalOptions::default(),
		config.target(),
		ledger,
	)?;
	let status = result.report.status();
	let score = result
		.report
		.published_cost()
		.cloned()
		.ok_or(match status {
			TerminalStatus::WorkLimit => Error::WorkLimit,
			TerminalStatus::StorageLimit => Error::StorageLimit,
			_ => Error::Unsupported("unscorable input forecast"),
		})?;
	let claim = *result.report.claim();
	let (program, allowances) = result.winner.map_or_else(
		|| (None, Vec::new()),
		|(program, lease)| (Some(program), vec![lease]),
	);
	Ok((score, program, claim, allowances, status))
}

pub(super) type Generated = (
	TargetForecast,
	Option<BoundRegion>,
	ScopedClaim,
	super::ownership::CandidateStorage,
	TerminalStatus,
);

pub(super) fn score_generated(
	source: &crate::QuantumRegion,
	bound: &BoundRegion,
	reservation: BudgetLease,
	config: &OptimizationOptions,
	ledger: &BudgetLedger,
) -> Result<Generated> {
	let frontier = super::ownership::frontier(source, ledger)?;
	let executable = ledger.publish_bound(bound, reservation)?;
	let (cost, terminal, claim, mut publication, status) = score_candidate(bound, config, ledger)?;
	let prefix = if terminal.is_some() {
		Some(executable)
	} else {
		publication.push(executable);
		None
	};
	Ok((
		cost,
		terminal,
		claim,
		super::ownership::CandidateStorage {
			publication,
			_frontier: Some(frontier),
			_prefix: prefix,
		},
		status,
	))
}
