//! Compare forecasts and account for terminal treatment under a shared budget.
use super::{
	BeamReport, BoundRegion, BudgetLease, BudgetLedger, Candidate, Error, FusedRegion, Result,
	ScopedClaim, StopReason, TargetForecast, TargetOptions, TerminalStatus,
};
use crate::{ApproximationMode, BudgetCategory, CostComparison, CostProfile, OptimizationTarget};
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

/// Higher-precedence stop reasons preserve the last admitted result and
/// cannot be overwritten by lower-precedence limits (ADR 0023).
pub(super) const fn stop_precedence(reason: StopReason) -> u8 {
	match reason {
		StopReason::Timeout | StopReason::WorkerFailed => 5,
		StopReason::WorkLimit | StopReason::StorageLimit => 4,
		StopReason::WorkerLimit => 3,
		StopReason::GeneratorLimit | StopReason::Unscorable => 2,
		StopReason::CandidateLimit | StopReason::RoundLimit => 1,
		StopReason::Complete | StopReason::Exhausted => 0,
	}
}

pub(super) const fn merge_stop_reason(current: StopReason, next: StopReason) -> StopReason {
	if stop_precedence(next) > stop_precedence(current) {
		next
	} else {
		current
	}
}

/// Returns `(better, was_unscorable)` by value — zero out-parameters.
pub(super) fn precedes(
	a: &TargetForecast,
	b: &TargetForecast,
	target: &OptimizationTarget,
	ledger: &BudgetLedger,
) -> Result<(bool, bool)> {
	let _work = ledger.reserve(BudgetCategory::Verification, 4096, 0)?;
	match target.compare_in_search(a, b, ledger)? {
		CostComparison::Better => Ok((true, false)),
		CostComparison::Unscorable => Ok((false, true)),
		CostComparison::Equal | CostComparison::Worse => Ok((false, false)),
	}
}

/// Keep terminal selection, budget ownership and status together through
/// every handoff, even for an unchanged executable.
pub(super) struct Scored {
	pub(super) cost: TargetForecast,
	pub(super) original_cost: Option<TargetForecast>,
	pub(super) reordered: bool,
	pub(super) terminal: Option<FusedRegion>,
	pub(super) claim: ScopedClaim,
	pub(super) ownership: super::ownership::CandidateStorage,
	pub(super) status: TerminalStatus,
	pub(super) fusion: Option<crate::FusionStatus>,
}

pub(super) fn score_candidate(
	bound: &BoundRegion,
	config: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<Scored> {
	let unchanged = ScopedClaim::unchanged(crate::OptimizerSnapshot::Bound(bound.snapshot_id()));
	if !matches!(config.target().profile(), CostProfile::NativeV2(_))
		|| matches!(config.approximation(), ApproximationMode::Global(_))
	{
		let cost = config.target().forecast_bound(bound, ledger)?;
		return Ok(Scored {
			original_cost: Some(cost.clone()),
			cost,
			reordered: false,
			terminal: None,
			claim: unchanged,
			ownership: super::ownership::CandidateStorage::default(),
			status: TerminalStatus::Complete,
			fusion: None,
		});
	}
	let result =
		crate::optimize::TerminalSearch::run(bound, config.terminal(), config.target(), ledger)?;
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
	let original_cost = result.report.original_cost().cloned();
	let reordered = result.report.reordered();
	let mut ownership = super::ownership::CandidateStorage::default();
	let terminal = result.winner.map(|(fused, lease)| {
		ownership.publication.push(lease);
		fused
	});
	Ok(Scored {
		cost: score,
		original_cost,
		reordered,
		terminal,
		claim: *result.report.claim(),
		ownership,
		status,
		fusion: Some(result.report.fusion_status()),
	})
}

pub(super) fn score_generated(
	source: &crate::QuantumRegion,
	bound: &BoundRegion,
	reservation: BudgetLease,
	config: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<Scored> {
	let frontier = super::ownership::frontier(source, ledger)?;
	let executable = ledger.publish_bound(bound, reservation)?;
	let mut scored = score_candidate(bound, config, ledger)?;
	scored.ownership.frontier = Some(frontier);
	if scored.terminal.is_some() {
		scored.ownership.prefix = Some(executable);
	} else {
		scored.ownership.publication.push(executable);
	}
	Ok(scored)
}

/// All generators retain their own evidence. They use the same target
/// comparison and incumbent update after admission succeeds.
pub(super) struct Selection<'a> {
	pub(super) best: usize,
	pub(super) target: &'a OptimizationTarget,
	pub(super) ledger: &'a BudgetLedger,
}

impl Selection<'_> {
	pub(super) fn admit(
		&mut self,
		candidate: Candidate,
		pool: &mut Vec<Candidate>,
		report: &mut BeamReport,
		stop: &mut StopReason,
	) -> Result<bool> {
		if candidate.scored.status != TerminalStatus::Complete {
			*stop = merge_stop_reason(*stop, terminal_stop(candidate.scored.status));
		}
		report.admitted = report
			.admitted
			.checked_add(1)
			.ok_or(Error::Budget("beam candidates"))?;
		report.maximum_frontier_operations = report
			.maximum_frontier_operations
			.max(candidate.bound.instructions().len());
		let latest = pool.len();
		let incumbent = pool.get(self.best).ok_or(Error::InvalidId)?;
		let (improves, unscorable) = precedes(
			&candidate.scored.cost,
			&incumbent.scored.cost,
			self.target,
			self.ledger,
		)?;
		if unscorable {
			report.unscorable_comparisons = report
				.unscorable_comparisons
				.checked_add(1)
				.ok_or(Error::Budget("beam comparisons"))?;
		}
		pool.push(candidate);
		if improves {
			self.best = latest;
		}
		Ok(improves)
	}
}
