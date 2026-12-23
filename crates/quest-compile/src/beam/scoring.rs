//! Compare forecasts and account for terminal treatment under a shared budget.
use super::{
	ApproximationMode, BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, CostComparison,
	CostProfile, Error, OptimizationOptions, OptimizationTarget, Result, RoundingStatus,
	StopReason, TargetForecast, TerminalOptions, TerminalPasses, TerminalStatus,
};
pub(super) fn budget_stop(reason: &str) -> StopReason {
	if reason.contains("byte") || reason.contains("storage") || reason.contains("allocation") {
		StopReason::StorageLimit
	} else {
		StopReason::WorkLimit
	}
}

pub(super) fn forecast_stop(error: Error) -> Result<StopReason> {
	match error {
		Error::Budget(reason) => Ok(budget_stop(reason)),
		Error::Unsupported(_) => Ok(StopReason::Unscorable),
		error => Err(error),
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
	RoundingStatus,
	Vec<BudgetLease>,
	TerminalStatus,
);

pub(super) fn score_candidate(
	bound: &BoundRegion,
	config: &OptimizationOptions,
	ledger: &BudgetLedger,
) -> Result<ScoredPublication> {
	if !matches!(config.target().profile(), CostProfile::NativeV2(_))
		|| matches!(config.approximation(), ApproximationMode::Global(_))
	{
		return Ok((
			config.target().forecast_bound(bound, ledger)?,
			None,
			RoundingStatus::Unchanged,
			Vec::new(),
			TerminalStatus::Complete,
		));
	}
	let retained = bound.retained_bytes()?;
	let copy = ledger.reserve(
		BudgetCategory::Candidate,
		0,
		u64::try_from(retained).map_err(|_| Error::Budget("beam terminal storage"))?,
	)?;
	let terminal =
		bound
			.clone()
			.schedule_and_fuse(TerminalOptions::default(), config.target(), ledger)?;
	if terminal.report().status() == TerminalStatus::Complete
		&& let Some(score) = terminal.report().published_cost().cloned()
	{
		let rounding = if terminal.report().rounding_changed() {
			RoundingStatus::NumericalFusionChanged
		} else {
			RoundingStatus::Unchanged
		};
		let (program, allowances) = terminal.into_parts();
		return Ok((
			score,
			Some(program),
			rounding,
			allowances,
			TerminalStatus::Complete,
		));
	}
	let status = terminal.report().status();
	let original = terminal.report().original_cost().cloned();
	drop(terminal);
	drop(copy);
	let score = match original {
		Some(score) => score,
		None if status == TerminalStatus::Unscorable => {
			return Err(Error::Unsupported("unscorable input forecast"));
		}
		None => config.target().forecast_bound(bound, ledger)?,
	};
	Ok((score, None, RoundingStatus::Unchanged, Vec::new(), status))
}
