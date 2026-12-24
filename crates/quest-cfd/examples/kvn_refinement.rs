//! One complete five-coordinate classical `KvN` refinement experiment.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Bounded diagnostic differences and timing; solver admission checks inputs"
)]
use clap::Parser;
use quest_cfd::{
	CfdError,
	cases::{CaseId, CaseRequest, ReferenceRequest},
	configuration_space::configuration_diagnostics::{concentration, regularization_resolution},
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	lift::{LiftAdapter, LiftKind, LiftLimits, LiftOutcome, LiftRequest},
};
use serde_json::json;

#[derive(Parser, serde::Serialize)]
struct Options {
	#[arg(long, default_value_t = 3)]
	cells: usize,
	#[arg(long, default_value_t = 1)]
	order: usize,
	#[arg(long, default_value_t = 1.0)]
	extent: f64,
	#[arg(long, default_value_t = 1.2)]
	width: f64,
	#[arg(long, default_value_t = 2)]
	minimum_support_samples: usize,
	#[arg(long, default_value_t = 0.001)]
	horizon: f64,
	#[arg(long, default_value_t = 4)]
	steps: u32,
	#[arg(long, default_value_t = 100_000)]
	max_dimension: usize,
	#[arg(long, default_value_t = 3_000_000)]
	max_entries: usize,
	#[arg(long, default_value_t = 268_435_456)]
	max_bytes: usize,
	/// Admits the lifted integration, and all of the ensemble's trajectories together.
	#[arg(long, default_value_t = 20_000_000_000)]
	max_work: usize,
}
fn experiment(o: &Options) -> Result<serde_json::Value, CfdError> {
	let case = CaseRequest::new(CaseId::Smoke).admit()?.assemble()?;
	let request = LiftRequest {
		configuration_extent: Some(o.extent),
		configuration_cells: Some(o.cells),
		configuration_order: Some(o.order),
		regularization_width: Some(o.width),
		..LiftRequest::new(LiftKind::Kvn)
	};
	let limits = LiftLimits {
		max_dimension: o.max_dimension,
		max_entries: o.max_entries,
		max_bytes: o.max_bytes,
	};
	// The reference reads the horizon alone, so one slab stands for any temporal grid.
	let grid = TemporalGrid::new(o.horizon, 1, TemporalOrder::Dg1)?;
	let LiftOutcome::Lifted(lift) = request.admit()?.lift(&case, &grid, limits)? else {
		return Err(CfdError::Assembly("a KvN lift is never an exact zero"));
	};
	let LiftAdapter::Kvn(kvn) = lift.adapter() else {
		return Err(CfdError::Assembly("a KvN request gave another lift"));
	};
	let center = case.initial_state();
	let sampling =
		regularization_resolution(kvn.grid(), center, o.width, o.minimum_support_samples)?;
	let steps = ReferenceRequest {
		dt: o.horizon / f64::from(o.steps),
		steps: o.steps,
		max_work: o.max_work,
	};
	let comparison = lift.lifted_reference(steps)?;
	let initial = kvn.grid().initial_bump(center, o.width)?;
	let deterministic = case.reference(steps)?.final_state;
	let deterministic_energy = case.model().energy(&deterministic)?;
	let distance = |a: &[f64], b: &[f64]| {
		a.iter()
			.zip(b)
			.fold(0_f64, |norm, (x, y)| norm.hypot(x - y))
	};
	let initial_means = &kvn
		.grid()
		.observables(&initial, |state| case.model().energy(state))?
		.coordinate_means;
	Ok(json!({
		"sampling":sampling,"lift":lift.evidence(),"comparison":comparison,
		"initial_concentration":concentration(kvn.grid(), &initial, None)?,
		"final_concentration":concentration(kvn.grid(), &comparison.lifted_state, None)?,
		"deterministic_reference": {"coordinates":deterministic,"kinetic_energy":deterministic_energy},
		"initial_sampled_regularization_coordinate_bias":distance(initial_means, center),
		"trajectory_sampled_regularization_coordinate_bias":distance(&comparison.classical.coordinate_means, &deterministic),
		"trajectory_sampled_regularization_energy_bias":(comparison.classical.mean_energy-deterministic_energy).abs(),
	}))
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
	let options = Options::parse();
	let start = std::time::Instant::now();
	let outcome = experiment(&options);
	let (status, result, error) = match outcome {
		Ok(v) => ("classical_validation", Some(v), None),
		Err(e) => ("rejected", None, Some(e.to_string())),
	};
	println!(
		"{}",
		serde_json::to_string_pretty(&json!({
			"schema":"quest-cfd-full-kvn-refinement-v2","status":status,"parameters":options,"result":result,"error":error,
			"elapsed_seconds":start.elapsed().as_secs_f64(),"physical_dimension":5,"viscosity":0.01,
			"physical_source":"PeriodicBdm1 complete periodic two-triangle nonlinear system",
			"quantum_execution":false,"convergence_certified":false,
			"error_contract": {
				"comparison":"mass-weighted nodal probability weak coordinate and kinetic-energy errors versus the identical full DG trajectory ensemble",
				"physical_discretization":"held fixed; no continuum error bound",
				"regularization":"sampled deterministic-limit bias; mixed with initial quadrature error until configuration refinement",
				"configuration":"weak observable discrepancy at fixed bump width; includes unresolved periodic-domain effects",
				"domain":"outer-cell occupation only; no outward flux or leakage certificate",
				"time":"two independent classical RK4 references; step refinement measures reference integration sensitivity, not temporal DG error",
				"encoding_polynomial_sampling":"not executed in this classical experiment",
				"combined_bound":null
			}
		}))?
	);
	Ok(())
}
