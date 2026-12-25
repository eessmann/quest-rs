//! Report initialization for target-directed beam search.
use super::{BeamReport, CompilerResult, Error, OptimizerSnapshot, ScopedClaim};

pub(super) fn initial_report(snapshot: OptimizerSnapshot) -> CompilerResult<BeamReport> {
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
