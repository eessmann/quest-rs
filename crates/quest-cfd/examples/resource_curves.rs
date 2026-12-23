//! Constructed five-coordinate CFD source costs; no state or dense unitary execution.
use quest_cfd::{
	CfdError,
	carleman::{CarlemanLimits, SymmetricCarleman},
	cases::{Case, CaseId, CaseRequest},
	configuration::ConfigurationGrid,
	constructed_resources::{
		ConstructedResourceLimits, InverseResourceRequest, ObservationResourceRequest,
		constructed_history_resources,
	},
	coordinate_values::{CoordinateObservable, DataIdentity, QueryCosts},
	history::HistorySystem,
	kvn_recipe::KvnRecipeLimits,
	probability_observation::{
		DiagonalRange, HistoryProjection, KvnKineticEnergy, SamplingRequest,
	},
	temporal_layout::{TemporalGrid, TemporalOrder},
};
use quest_numerics::{Complex64, SparseLimits};
use serde_json::{Value, json};
use std::time::Instant;
/// The point both lifts start from, close enough to rest for the coarse configuration grid.
const CENTER: [f64; 5] = [0.04, -0.03, 0.02, 0.05, -0.01];
fn smoke() -> Result<Case, CfdError> {
	CaseRequest::new(CaseId::Smoke).admit()?.assemble()
}
/// The first degree-one monomial's population among the degree-one monomials, which the public
/// symmetric ordering puts first.
struct FirstDegreeOne {
	lifted: usize,
	physical: usize,
	range: DiagonalRange,
}
impl CoordinateObservable for FirstDegreeOne {
	fn dimension(&self) -> usize {
		self.lifted
	}
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: size_of::<Self>(),
			query_bytes: 0,
			query_work: 4,
		}
	}
	fn selection_work(&self) -> usize {
		2
	}
	fn identity(&self) -> DataIdentity {
		DataIdentity::hasher("example-first-degree-one")
			.words(
				[self.lifted, self.physical].map(|count| u64::try_from(count).unwrap_or(u64::MAX)),
			)
			.finish()
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError> {
		if index >= self.lifted {
			return Err(CfdError::InvalidInput("monomial index"));
		}
		Ok((index < self.physical).then(|| f64::from(u8::from(index == 0))))
	}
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
fn kvn(
	order: usize,
	temporal_grid: &TemporalGrid,
	limits: ConstructedResourceLimits,
	inverse: bool,
) -> Result<Value, CfdError> {
	let started = Instant::now();
	let case = smoke()?;
	let model = case.model();
	let physical = model.dimension();
	let grid = ConfigurationGrid::uniform(physical, -0.3, 0.3, 1, order, 4096)?;
	let generator = grid.generator(model, SparseLimits::default())?;
	let generator_nonzeros = generator.nnz();
	let initial = grid.initial_bump(&CENTER, 0.55)?;
	let history =
		HistorySystem::assemble(&generator, &initial, temporal_grid, SparseLimits::default())?;
	let energy = KvnKineticEnergy::new(&grid, model, KvnRecipeLimits::default())?;
	drop(initial);
	drop(generator);
	drop(case);
	let build_seconds = started.elapsed().as_secs_f64();
	let layout = history.layout();
	let observation = inverse.then(|| ObservationResourceRequest {
		sampling: sampling(),
		description: "full mass-orthonormal KvN kinetic energy conditional on inverse/last stored temporal node; ensemble-to-trajectory bias unestablished",
		selection: HistoryProjection::TemporalNode(layout.final_node()),
		observable: &energy,
		max_validation_work: 1_000_000_000,
	});
	let result = constructed_history_resources(
		&history,
		ConstructedResourceLimits {
			// The borrowed grid and energy owner are also live in count-only runs. The energy
			// declares this same payload itself when a sampling request passes it.
			external_retained_bytes: if inverse {
				0
			} else {
				energy.costs().retained_bytes
			},
			..limits
		},
		inverse.then_some(InverseResourceRequest::default()),
		observation,
	)?;
	Ok(
		json!({"lift":"kvn","all_physical_coordinates":physical,"configuration_order":order,"generator_nonzeros":generator_nonzeros,"exact_zero_generator":generator_nonzeros==0,"configuration_nodes":grid.dimension(),"slabs":layout.slabs(),"temporal_order":layout.order().degree(),"horizon":layout.horizon(),"physical_order":1,"configuration_boundary":"periodic central; bump touches boundary; not boundary-resolved", "physical_response_accuracy_established":false,"history_build_seconds":build_seconds,"history_build_peak_bytes":null,"resources":result}),
	)
}
fn carleman(
	temporal_grid: &TemporalGrid,
	limits: ConstructedResourceLimits,
	inverse: bool,
) -> Result<Value, CfdError> {
	let started = Instant::now();
	let case = smoke()?;
	let physical = case.model().dimension();
	let ode = case
		.polynomial_ode(mathcore::multivariate::PolynomialLimits::default())?
		.ode;
	let hierarchy = SymmetricCarleman::new(ode, 2, 0.2, CarlemanLimits::default())?;
	let initial = hierarchy
		.lift(&CENTER)?
		.into_iter()
		.map(|x| Complex64::new(x, 0.))
		.collect::<Vec<_>>();
	let history = HistorySystem::assemble_dynamics(
		&hierarchy,
		&initial,
		temporal_grid,
		SparseLimits::default(),
	)?;
	let lifted = hierarchy.dimension();
	drop(initial);
	drop(hierarchy);
	drop(case);
	let build_seconds = started.elapsed().as_secs_f64();
	let layout = history.layout();
	let population = FirstDegreeOne {
		lifted,
		physical,
		range: DiagonalRange::new(0., 1.)?,
	};
	let observation = inverse.then(|| ObservationResourceRequest {
		sampling: sampling(),
		description: "normalized first degree-one monomial population conditional on inverse/degree-one/last temporal node; not amplitude reconstruction or KvN-energy equality",
		selection: HistoryProjection::TemporalNode(layout.final_node()),
		observable: &population,
		max_validation_work: 1_000_000_000,
	});
	let result = constructed_history_resources(
		&history,
		limits,
		inverse.then_some(InverseResourceRequest::default()),
		observation,
	)?;
	Ok(
		json!({"lift":"symmetric-carleman","all_physical_coordinates":physical,"fixed_lift_order":2,"physical_scale":0.2,"lift_dimension":lifted,"slabs":layout.slabs(),"temporal_order":layout.order().degree(),"horizon":layout.horizon(),"physical_order":1,"truncation_accuracy_established":false,"history_build_seconds":build_seconds,"history_build_peak_bytes":null,"resources":result}),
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
			for order in [1, 2] {
				rows.push(kvn(order, &temporal_grid, limits, inverse)?);
			}
			rows.push(carleman(&temporal_grid, limits, inverse)?);
		}
	}
	println!(
		"{}",
		serde_json::to_string_pretty(
			&json!({"schema":"quest-cfd-constructed-resource-curves-v2","source":"complete PeriodicBdm1 two-triangle mass-orthonormal five-coordinate chart, viscosity0.01","same_complete_physical_model":true,"physical_order":1,"temporal_orders":[1,2],"carleman_order":2,"equal_accuracy_comparison":false,"quantum_execution":false,"native_dispatch_or_fault_tolerant_costs":null,"history_build_peak_scope":"unavailable; preceding bounded stored history baseline is timed separately", "sampling_premises":"illustrative caller hypotheses, not simulator-derived or certified","rows":rows})
		)?
	);
	Ok(())
}
