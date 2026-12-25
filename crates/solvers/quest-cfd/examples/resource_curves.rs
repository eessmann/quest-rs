//! Constructed five-coordinate CFD source costs; no state or dense unitary execution.
use quest_cfd::{
	CfdError,
	cases::{CaseId, CaseRequest},
	histories::history::HistorySystem,
	histories::stream_history::HistoryStreamLimits,
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	lift::{CarlemanDegreeOne, LiftAdapter, LiftKind, LiftLimits, LiftOutcome, LiftRequest},
	readout::coordinate_values::CoordinateObservable,
	readout::probability_observation::{HistoryProjection, SamplingRequest},
	resources::constructed::{
		ConstructedResourceLimits, ConstructedResourceReport, InverseResourceRequest,
		ObservationResourceRequest, constructed_history_resources,
	},
};
use quest_numerics::SparseLimits;
use serde_json::{Value, json};
use std::time::Instant;
/// Both lifts of the smoke case, around one centre that is close enough to rest for the coarse
/// configuration grid.
fn requests() -> [LiftRequest; 3] {
	let center = Some(vec![0.04, -0.03, 0.02, 0.05, -0.01]);
	let kvn = |order| LiftRequest {
		center: center.clone(),
		configuration_extent: Some(0.3),
		configuration_cells: Some(1),
		configuration_order: Some(order),
		regularization_width: Some(0.55),
		..LiftRequest::new(LiftKind::Kvn)
	};
	[
		kvn(1),
		kvn(2),
		LiftRequest {
			center: center.clone(),
			carleman_order: Some(2),
			carleman_scale: Some(0.2),
			..LiftRequest::new(LiftKind::Carleman)
		},
	]
}
const fn sampling() -> SamplingRequest<'static> {
	SamplingRequest {
		absolute_error: 0.05,
		failure_probability: 0.05,
		joint_success_lower_bound: 0.001,
		success_bound_provenance: "illustrative external joint inverse/temporal/degree success hypothesis; not derived from simulator or certified for this CFD source",
		max_selected_shots: 1_000_000,
		max_attempted_shots: 1_000_000_000,
		max_provenance_bytes: 4096,
		systematic_bias_bound: None,
	}
}
/// Count one history's circuits, and with `inverse` also plan to sample `observable`.
fn count(
	history: &HistorySystem,
	observable: &dyn CoordinateObservable,
	description: &str,
	mut limits: ConstructedResourceLimits,
	inverse: bool,
) -> Result<ConstructedResourceReport, CfdError> {
	if !inverse {
		// The observable's owner is live in count-only runs too. It declares this payload itself
		// when a sampling request passes it.
		limits.external_retained_bytes = limits
			.external_retained_bytes
			.saturating_add(observable.costs().retained_bytes);
	}
	constructed_history_resources(
		history,
		limits,
		inverse.then_some(InverseResourceRequest::default()),
		inverse.then(|| ObservationResourceRequest {
			sampling: sampling(),
			description,
			selection: HistoryProjection::TemporalNode(history.layout().final_node()),
			observable,
			max_validation_work: 1_000_000_000,
		}),
	)
}
fn row(
	request: &LiftRequest,
	temporal_grid: &TemporalGrid,
	mut limits: ConstructedResourceLimits,
	inverse: bool,
) -> Result<Value, CfdError> {
	let started = Instant::now();
	let case = CaseRequest::new(CaseId::Smoke).admit()?.assemble()?;
	let LiftOutcome::Lifted(lift) =
		request
			.admit()?
			.lift(&case, temporal_grid, LiftLimits::default())?
	else {
		return Err(CfdError::Assembly("the smoke case is not at rest"));
	};
	let history = lift.stored_history(SparseLimits::default())?;
	let build_seconds = started.elapsed().as_secs_f64();
	// The lift stays live while its history is counted.
	let streamed = lift.streamed_history(HistoryStreamLimits::default())?;
	limits.external_retained_bytes = streamed
		.resources()
		.peak_managed_bytes
		.saturating_add(lift.initial().costs().retained_bytes);
	let (generator_nonzeros, resources) = match lift.adapter() {
		LiftAdapter::Kvn(kvn) => (
			Some(kvn.generator(SparseLimits::default())?.nnz()),
			count(
				&history,
				&kvn.kinetic_energy()?,
				"full mass-orthonormal KvN kinetic energy conditional on inverse/last stored temporal node; ensemble-to-trajectory bias unestablished",
				limits,
				inverse,
			)?,
		),
		LiftAdapter::Carleman(carleman) => (
			None,
			count(
				&history,
				&CarlemanDegreeOne::indicator(carleman.layout(), 0)?,
				"first physical coordinate's share of the degree-one population, conditional on inverse/degree-one/last temporal node; not moment recovery or KvN-energy equality",
				limits,
				inverse,
			)?,
		),
	};
	let layout = history.layout();
	Ok(
		json!({"lift":lift.evidence(),"generator_nonzeros":generator_nonzeros,"exact_zero_generator":generator_nonzeros.map(|count| count==0),"slabs":layout.slabs(),"temporal_order":layout.order().degree(),"horizon":layout.horizon(),"physical_order":1,"physical_response_accuracy_established":false,"history_build_seconds":build_seconds,"history_build_peak_bytes":null,"resources":resources}),
	)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
	let mut limits = ConstructedResourceLimits {
		max_matching_work: 10_000_000_000_000,
		max_count_work: 200_000_000,
		max_gates_per_orientation: 100_000_000,
		..ConstructedResourceLimits::default()
	};
	let mut inverse = false;
	let mut arguments = std::env::args().skip(1);
	while let Some(argument) = arguments.next() {
		match argument.as_str() {
			"--inverse-plan" => inverse = true,
			"--count-work" => {
				limits.max_count_work = arguments
					.next()
					.ok_or("count allowance required")?
					.parse()?;
			}
			_ => return Err("unknown resource curve argument".into()),
		}
	}
	let mut rows = Vec::new();
	for temporal_order in [TemporalOrder::Dg1, TemporalOrder::Dg2] {
		for slabs in [1, 2] {
			let temporal_grid = TemporalGrid::new(0.001, slabs, temporal_order)?;
			for request in requests() {
				rows.push(row(&request, &temporal_grid, limits, inverse)?);
			}
		}
	}
	println!(
		"{}",
		serde_json::to_string_pretty(
			&json!({"schema":"quest-cfd-constructed-resource-curves-v3","source":"complete PeriodicBdm1 two-triangle mass-orthonormal five-coordinate chart, viscosity0.01","same_complete_physical_model":true,"physical_order":1,"temporal_orders":[1,2],"carleman_order":2,"equal_accuracy_comparison":false,"quantum_execution":false,"native_dispatch_or_fault_tolerant_costs":null,"history_build_peak_scope":"unavailable; preceding bounded stored history baseline is timed separately", "sampling_premises":"illustrative caller hypotheses, not simulator-derived or certified","rows":rows})
		)?
	);
	Ok(())
}
