//! Input routing and publication of accepted execution snapshots.
#[cfg(feature = "workers")]
use super::WorkerContext;
use super::adapter::{bound_as_ideal, structured_error};
use super::scoring::{forecast_stop, score_candidate, terminal_stop};
use super::search::SearchOwner;
use super::{
	BeamOptions, BeamReport, BeamRun, BoundRegion, BudgetLedger, CompilerResult, Error,
	OptimizationOptions, OptimizerInput, OptimizerSnapshot, ScopedClaim,
};

fn initial_report(snapshot: OptimizerSnapshot) -> CompilerResult<BeamReport> {
	let mut selected_steps = Vec::new();
	selected_steps
		.try_reserve_exact(super::MAX_STEPS)
		.map_err(|_| Error::Budget("selected step storage"))?;
	Ok(BeamReport {
		claim: ScopedClaim::unchanged(snapshot),
		selected_steps,
		fusion: None,
		rounds: 0,
		generated: 0,
		admitted: 0,
		maximum_frontier_operations: 0,
		unscorable_comparisons: 0,
		generator_budget_exhaustions: 0,
		structured: None,
		#[cfg(feature = "workers")]
		worker_requests: 0,
		#[cfg(feature = "workers")]
		worker_trace: Vec::new(),
		#[cfg(feature = "workers")]
		exact_regions: Vec::new(),
		#[cfg(feature = "workers")]
		retained_exact_history: None,
		#[cfg(feature = "workers")]
		local_rotations: Vec::new(),
		#[cfg(feature = "workers")]
		cumulative_error: None,
		#[cfg(feature = "workers")]
		retained_approx_history: None,
		#[cfg(feature = "workers")]
		worker_failures: Vec::new(),
		#[cfg(feature = "workers")]
		worker_declines: 0,
		#[cfg(feature = "workers")]
		exact_mitm_statuses: Vec::new(),
		#[cfg(feature = "workers")]
		approx_mitm_statuses: Vec::new(),
		#[cfg(feature = "workers")]
		approx_regions: Vec::new(),
	})
}

pub(super) fn run_inner(
	(input, input_lease): (OptimizerInput, super::BudgetLease),
	config: &OptimizationOptions,
	ledger: &BudgetLedger,
	beam: BeamOptions,
	#[cfg(feature = "workers")] worker: Option<WorkerContext<'_>>,
) -> CompilerResult<BeamRun> {
	let snapshot = input.snapshot_id();
	let report = initial_report(snapshot)?;
	let mut result = match input {
		OptimizerInput::Region { source, bound } => SearchOwner::run_region(
			source,
			bound,
			config,
			ledger,
			beam,
			report,
			#[cfg(feature = "workers")]
			worker,
		),
		OptimizerInput::Bound(bound) => run_bound(
			bound,
			config,
			ledger,
			beam,
			report,
			#[cfg(feature = "workers")]
			worker,
		),
		OptimizerInput::VerifiedStructured(program) => {
			let pipeline = match crate::StructuredPipelineReport::reserve(ledger) {
				Ok(lease) => lease,
				Err(error) => {
					return Ok(BeamRun {
						input: OptimizerInput::VerifiedStructured(program),
						stop_reason: forecast_stop(error)?,
						report,
						allowances: vec![input_lease],
					});
				}
			};
			let outcome = program
				.optimize_structured_admitted(config, ledger, input_lease, pipeline)
				.map_err(structured_error)?;
			let mut report = report;
			report.rounds = 1;
			report.generated = 1;
			report.admitted = outcome
				.report()
				.exact_report()
				.map_or(0, |exact| exact.rewrites.len());
			let selected = outcome.report();
			report.select(
				selected
					.exact_report()
					.map(crate::StructuredQuantumReport::claim)
					.into_iter()
					.chain(
						selected
							.terminal_report()
							.map(crate::StructuredTerminalReport::claim),
					)
					.copied(),
				crate::OptimizerSnapshot::Structured(outcome.program().ssa().snapshot()),
			)?;
			report.fusion = selected
				.terminal_report()
				.and_then(crate::StructuredTerminalReport::fusion_status);
			let stop_reason = terminal_stop(outcome.report().status());
			let (program, structured, allowances) = outcome.into_parts();
			report.structured = Some(structured);
			return Ok(BeamRun {
				input: OptimizerInput::VerifiedStructured(program),
				stop_reason,
				report,
				allowances,
			});
		}
	}?;
	if result.input.snapshot_id() == snapshot {
		result.allowances.push(input_lease);
	}
	Ok(result)
}

pub(super) fn run_bound(
	bound: BoundRegion,
	config: &OptimizationOptions,
	ledger: &BudgetLedger,
	beam: BeamOptions,
	mut report: BeamReport,
	#[cfg(feature = "workers")] worker: Option<WorkerContext<'_>>,
) -> CompilerResult<BeamRun> {
	let fallback = |bound, report, error| -> CompilerResult<BeamRun> {
		Ok(BeamRun {
			input: OptimizerInput::Bound(bound),
			stop_reason: forecast_stop(error)?,
			report,
			allowances: Vec::new(),
		})
	};
	let preparation = match super::ownership::reserve_adapter(&bound, ledger) {
		Ok(lease) => lease,
		Err(error) => return fallback(bound, report, error),
	};
	if let Some(ideal) = bound_as_ideal(&bound)? {
		let original_bindings = bound.binding_storage().clone();
		let original_source = bound.source_snapshot_id();
		let mut bound = bound;
		bound.retain_source(ideal.snapshot_id(), bound.binding_storage().clone())?;
		let mut result = SearchOwner::run_region(
			Box::new(ideal),
			bound,
			config,
			ledger,
			beam,
			report,
			#[cfg(feature = "workers")]
			worker,
		)?;
		if let OptimizerInput::Region { mut bound, .. } = result.input {
			bound.retain_source(original_source, original_bindings)?;
			result.input = OptimizerInput::Bound(bound);
		}
		return Ok(result);
	}
	drop(preparation);
	// An unsupported operation cannot become an ideal generator input by
	// retrying the same conversion. Native scoring can still accept the bound form.
	let scored = match score_candidate(&bound, config, ledger) {
		Ok(value) => value,
		Err(error) => return fallback(bound, report, error),
	};
	report.rounds = 1;
	report.generated = 1;
	report.admitted = usize::from(scored.terminal.is_some());
	report.fusion = scored.fusion;
	let selected = scored.terminal.unwrap_or(bound);
	report.select(
		[scored.claim],
		OptimizerSnapshot::Bound(selected.snapshot_id()),
	)?;
	Ok(BeamRun {
		input: OptimizerInput::Bound(selected),
		stop_reason: terminal_stop(scored.status),
		report,
		allowances: scored.ownership.publication,
	})
}
