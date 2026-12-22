//! Research workflows: execution reports never promote resource estimates into solved cases.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "Dimensions and CLI inputs are checked before bounded numerical assembly"
)]
mod lift;

use clap::{
	Args, Parser, Subcommand,
	builder::{PossibleValuesParser, TypedValueParser as _},
};
use lift::LiftKind;
use mathcore::multivariate::PolynomialLimits;
use quest_cfd::{
	CfdError,
	carleman::{CarlemanLimits, SymmetricCarleman},
	carleman_certificate::{TruncationCertificate, admit_truncation},
	cases::{Case, CaseId, CaseRequest, ReferenceRequest},
	configuration::ConfigurationGrid,
	constructed_resources::{
		ConstructedResourceLimits, InverseResourceRequest, ObservationResourceRequest,
		constructed_history_resources,
	},
	cylinder::CylinderMesh,
	history::HistorySystem,
	physical_model::PhysicalModel,
	polynomial::{PolynomialOde, ScalingEvidence},
	probability_observation::{DiagonalRange, SamplingRequest},
	resources::{ResourceRequest, estimate, estimate_carleman, estimate_symbolic},
	solve::{
		RhsPreparation, SolveBackend, SolveBudget, solve_history_with_backend,
		solve_history_with_reference_spectrum,
	},
};
use quest_numerics::{Complex64, SparseLimits};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Parser)]
#[command(about = "Full-DG CFD / KvN / global QSVT research example", version)]
struct Cli {
	#[command(subcommand)]
	command: Command,
}
#[derive(Subcommand)]
enum Command {
	/// Integrate the identical complete physical DG system classically.
	Reference {
		#[command(flatten)]
		case: CaseOptions,
		#[command(flatten)]
		lift: LiftOptions,
		#[arg(long)]
		dt: Option<f64>,
		#[arg(long)]
		steps: Option<u32>,
		/// Greatest admitted integration work; default is one billion work units.
		#[arg(long)]
		max_classical_work: Option<usize>,
	},
	/// Assemble the full configuration generator and global causal time operator.
	Build {
		#[command(flatten)]
		case: CaseOptions,
		#[command(flatten)]
		discretization: Discretization,
	},
	/// Construct and count real encoding/preparation costs on an explicitly bounded stored history.
	ResourceBuild {
		#[command(flatten)]
		case: CaseOptions,
		#[command(flatten)]
		discretization: Discretization,
		#[command(flatten)]
		resources: ConstructedOptions,
	},
	/// Execute a bounded whole-state QSVT circuit reference and check the physical residual.
	Solve {
		#[command(flatten)]
		case: CaseOptions,
		#[command(flatten)]
		discretization: Discretization,
		#[arg(long, default_value_t = 0.01)]
		residual: f64,
		#[arg(long, default_value_t = 2047)]
		max_degree: usize,
		#[arg(long, default_value_t = 1_000_000_000)]
		max_state_query_work: u64,
		#[arg(long)]
		no_certify: bool,
		/// Opt in to bounded dense classical spectral evidence (at most 512 history coordinates).
		#[arg(long)]
		reference_spectral_bound: bool,
		#[arg(
			long,
			default_value_t,
			value_parser = PossibleValuesParser::new(SolveBackend::ALL.map(SolveBackend::name))
				.try_map(|name| name.parse::<SolveBackend>())
		)]
		backend: SolveBackend,
		#[arg(
			long,
			default_value_t,
			value_parser = PossibleValuesParser::new(RhsPreparation::ALL.map(RhsPreparation::name))
				.try_map(|name| name.parse::<RhsPreparation>())
		)]
		rhs_preparation: RhsPreparation,
	},
	/// Exact untruncated tensor accounting; does not construct a quantum state.
	Estimate {
		#[command(flatten)]
		case: CaseOptions,
		#[command(flatten)]
		lift: LiftOptions,
		#[arg(long, default_value_t = 4)]
		configuration_coefficients: u32,
		#[arg(long, default_value_t = 10)]
		time_elements: u64,
		#[arg(long, default_value_t = 2)]
		temporal_coefficients: u32,
		#[arg(long, default_value_t = 16)]
		auxiliary_qubits: usize,
		#[arg(long, default_value = "268435456")]
		statevector_budget: String,
	},
}
#[derive(Clone, Args)]
struct ConstructedOptions {
	#[arg(long, default_value_t = 20_000_000)]
	count_work: usize,
	#[arg(long, default_value_t = 10_000_000)]
	gates_per_orientation: usize,
	#[arg(long, default_value_t = 1_000_000_000_000_u64)]
	matching_work: u64,
	#[arg(long)]
	inverse_plan: bool,
	#[arg(long, default_value_t = 0.03)]
	approximation_tolerance: f64,
	#[arg(long, default_value_t = 2047)]
	max_degree: usize,
	#[arg(long, default_value_t = 8_589_934_592_usize)]
	synthesis_work: usize,
	#[arg(long, requires_all = ["inverse_plan", "joint_success_lower_bound", "success_provenance"])]
	sample_error: Option<f64>,
	#[arg(long)]
	joint_success_lower_bound: Option<f64>,
	#[arg(long)]
	success_provenance: Option<String>,
	#[arg(long, default_value_t = 0.05)]
	sample_failure: f64,
	#[arg(long)]
	systematic_bias_bound: Option<f64>,
	#[arg(long, default_value_t = 1_000_000)]
	max_selected_shots: u64,
	#[arg(long, default_value_t = 1_000_000_000)]
	max_attempted_shots: u64,
}
/// The catalogue's request, flag by flag; it decides which ones a case takes.
#[derive(Clone, Args)]
struct CaseOptions {
	#[arg(
		long,
		default_value_t = CaseId::Smoke,
		value_parser = PossibleValuesParser::new(CaseId::ALL.map(CaseId::name))
			.try_map(|name| name.parse::<CaseId>())
	)]
	case: CaseId,
	#[arg(long)]
	physical_order: Option<usize>,
	/// Reynolds number of a Navier-Stokes case.
	#[arg(long)]
	reynolds: Option<u32>,
	/// Subdivisions per axis of a Taylor-Green or cavity box.
	#[arg(long)]
	mesh: Option<u32>,
	/// Cells of a one-dimensional case.
	#[arg(long)]
	cells: Option<u32>,
	/// Initial amplitude of a one-dimensional case.
	#[arg(long)]
	initial_amplitude: Option<f64>,
	/// Angular sectors around a cylinder.
	#[arg(long)]
	cylinder_sectors: Option<u32>,
	/// Radial layers around a cylinder.
	#[arg(long)]
	cylinder_layers: Option<u32>,
}
impl CaseOptions {
	fn request(&self) -> CaseRequest {
		let mesh = CylinderMesh::default();
		CaseRequest {
			id: self.case,
			order: self.physical_order,
			reynolds: self.reynolds,
			mesh: self.mesh,
			cells: self.cells,
			amplitude: self.initial_amplitude,
			cylinder: (self.cylinder_sectors.is_some() || self.cylinder_layers.is_some()).then(
				|| CylinderMesh {
					sectors: self.cylinder_sectors.unwrap_or(mesh.sectors),
					layers: self.cylinder_layers.unwrap_or(mesh.layers),
				},
			),
		}
	}
	fn assemble(&self) -> Result<Case, CfdError> {
		self.request().admit()?.assemble()
	}
}
/// History defaults differ between the one-dimensional cases and the flows.
const fn is_one_dimensional(case: CaseId) -> bool {
	matches!(case, CaseId::Burgers | CaseId::Kdv | CaseId::Airy)
}
#[derive(Clone, Args)]
struct LiftOptions {
	#[arg(long, value_enum, default_value = "kvn")]
	lift: LiftKind,
	#[arg(long, default_value_t = 4)]
	carleman_order: usize,
	/// Explicit experimental physical scale; no theorem certificate is implied.
	#[arg(long, conflicts_with = "certify_carleman")]
	carleman_scale: Option<f64>,
	/// Require an interval-checked continuous Carleman truncation bound for the recorded ODE.
	#[arg(long)]
	certify_carleman: bool,
}
#[derive(Clone, Args)]
struct Discretization {
	#[command(flatten)]
	lift: LiftOptions,
	#[arg(long, default_value_t = 1.0)]
	configuration_extent: f64,
	#[arg(long, default_value_t = 2)]
	configuration_cells: usize,
	#[arg(long, default_value_t = 1)]
	configuration_order: usize,
	#[arg(long, default_value_t = 1.2)]
	regularization_width: f64,
	#[arg(long)]
	horizon: Option<f64>,
	#[arg(long)]
	time_cells: Option<usize>,
	#[arg(long, default_value_t = 1)]
	time_order: usize,
	#[arg(long, default_value_t = 1_048_576)]
	max_dimension: usize,
	#[arg(long, default_value_t = 4_194_304)]
	max_entries: usize,
	#[arg(long, default_value_t = 268_435_456)]
	max_bytes: usize,
}
impl Discretization {
	fn horizon(&self, case: CaseId) -> f64 {
		self.horizon
			.unwrap_or_else(|| if is_one_dimensional(case) { 0.1 } else { 0.01 })
	}
	fn time_cells(&self, case: CaseId) -> usize {
		self.time_cells
			.unwrap_or_else(|| if is_one_dimensional(case) { 2 } else { 1 })
	}
}
fn reference(
	options: &CaseOptions,
	lift: &LiftOptions,
	dt: Option<f64>,
	steps: Option<u32>,
	max_classical_work: Option<usize>,
) -> Result<Value, CfdError> {
	let admitted = options.request().admit()?;
	let defaults = admitted.reference_defaults();
	let request = ReferenceRequest {
		dt: dt.unwrap_or(defaults.dt),
		steps: steps.unwrap_or(defaults.steps),
		max_work: max_classical_work.unwrap_or(defaults.max_work),
	};
	let case = admitted.assemble()?;
	if lift.lift == LiftKind::Carleman {
		return reference_carleman(&case, lift, request);
	}
	Ok(
		json!({"status":"classical-reference-executed","benchmark_convergence_established":false,"quantum_execution":false,"reference":case.reference(request)?}),
	)
}
fn select_carleman_scaling(
	ode: &PolynomialOde,
	initial: &[f64],
	horizon: f64,
	options: &LiftOptions,
) -> Result<(ScalingEvidence, Option<TruncationCertificate>), CfdError> {
	let mut scaling = ode.experimental_scaling(initial, horizon)?;
	if !options.certify_carleman || scaling.scale.is_none() {
		return Ok((scaling, None));
	}
	let admission = admit_truncation(ode, initial, horizon, options.carleman_order)?;
	let certificate = admission
		.certificate
		.ok_or_else(|| CfdError::Unsupported(admission.reason.into()))?;
	scaling.scale = Some(certificate.scale());
	scaling.rc_upper = Some(certificate.rc_upper());
	scaling.corrected_forcing_hypothesis = true;
	scaling.status = "admitted continuous Carleman truncation scale for recorded polynomial ODE; other errors remain separate".into();
	Ok((scaling, Some(certificate)))
}
fn reference_carleman(
	case: &Case,
	options: &LiftOptions,
	request: ReferenceRequest,
) -> Result<Value, CfdError> {
	let ReferenceRequest {
		dt,
		steps,
		max_work,
	} = request;
	if !dt.is_finite() || dt <= 0. || steps == 0 || steps > 1_000_000 {
		return Err(CfdError::InvalidInput(
			"invalid classical reference step/count",
		));
	}
	let model = case.model();
	let initial = case.initial_state();
	let horizon = dt * f64::from(steps);
	let (ode, extraction) = polynomial_ode(case, CarlemanLimits::default().max_bytes)?;
	let evidence = ode.coefficient_evidence(horizon)?;
	let (scaling, truncation_certificate) =
		select_carleman_scaling(&ode, initial, horizon, options)?;
	let Some(default_scale) = scaling.scale else {
		return Ok(
			json!({"status":"exact-zero-trajectory","quantum_execution":false,"physical_coordinates":initial,"scaling_evidence":scaling}),
		);
	};
	let hierarchy = SymmetricCarleman::new(
		ode,
		options.carleman_order,
		options.carleman_scale.unwrap_or(default_scale),
		CarlemanLimits::default(),
	)?;
	let lifted = hierarchy.integrate_rk4(initial, dt, steps)?;
	let recovered = hierarchy.recover(&lifted)?;
	let reference = model.integrate(initial, dt, steps, max_work)?;
	let error = recovered
		.iter()
		.zip(&reference)
		.fold(0_f64, |sum, (a, b)| sum.hypot(a - b));
	Ok(
		json!({"status":"classical-reference-executed","quantum_execution":false,"benchmark_convergence_established":false,"case":case.admitted().request().id,"horizon":horizon,"steps":steps,"coefficient_extraction":extraction,"coefficient_evidence":evidence,"scaling_evidence":scaling,"continuous_carleman_truncation_certificate":truncation_certificate,"explicit_scale_override":options.carleman_scale,"scaling_evidence_applies_to_override":options.carleman_scale.is_none(),"reference":{"physical_coordinates":reference,"energy":model.energy(&reference)?},"carleman_reference":{"order":hierarchy.order(),"dimension":hierarchy.dimension(),"physical_scale":hierarchy.scale(),"physical_coordinates":recovered,"absolute_coordinate_error":error,"physical_reconstruction_defect":hierarchy.physical_reconstruction_defect(horizon,&lifted)?,"lift_chain_rule_truncation_defect":hierarchy.reconstruction_defect(horizon,&recovered)?},"temporal_discretization":"classical RK4 in both trajectories; global quantum history uses temporal DG"}),
	)
}
enum BuiltLift {
	Kvn(ConfigurationGrid),
	Carleman(SymmetricCarleman),
}
struct Built {
	case: Case,
	lift: Option<BuiltLift>,
	history: Option<HistorySystem>,
	report: Value,
	exact_zero: bool,
}
fn build(options: &CaseOptions, args: &Discretization) -> Result<Built, CfdError> {
	let case = options.assemble()?;
	if args.lift.lift == LiftKind::Carleman {
		return build_carleman(case, args);
	}
	let id = case.admitted().request().id;
	let model = case.model();
	let grid = ConfigurationGrid::uniform(
		model.dimension(),
		-args.configuration_extent,
		args.configuration_extent,
		args.configuration_cells,
		args.configuration_order,
		args.max_dimension,
	)?;
	let limits = SparseLimits {
		max_dimension: args.max_dimension,
		max_entries: args.max_entries,
		max_bytes: args.max_bytes,
		..SparseLimits::default()
	};
	let generator = grid.generator(model, limits)?;
	let initial = grid.initial_bump(case.initial_state(), args.regularization_width)?;
	let initial_observables = grid.observables(&initial, |x| model.energy(x))?;
	let history = HistorySystem::assemble(
		&generator,
		&initial,
		args.horizon(id),
		args.time_cells(id),
		args.time_order,
		limits,
	)?;
	let (bound, bound_rejection) = match history.spectral_bounds(limits) {
		Ok(b) => (
			Some(
				json!({"lower":b.lower(),"upper":b.upper(),"evidence":format!("{:?}",b.evidence())}),
			),
			None,
		),
		Err(error) => (None, Some(error.to_string())),
	};
	let report = json!({"status":"construction-only","case":case.admitted().request().id,"full_dg_diagnostics":case.diagnostics(),"independent_coordinates":model.dimension(),"configuration_dimension":grid.dimension(),"configuration_order":args.configuration_order,"configuration_cells_per_axis":args.configuration_cells,"configuration_bounds":grid.bounds(),"configuration_boundary":"central periodic numerical closure; truncation leakage requires refinement","regularization_width":args.regularization_width,"initial_observables":initial_observables,"generator_nonzeros":generator.nnz(),"history_dimension":history.operator().rows(),"history_nonzeros":history.operator().nnz(),"time_order":args.time_order,"horizon":args.horizon(id),"lift":"kvn","spectral_bounds":bound,"spectral_bound_rejection":bound_rejection,"normal_equations":false,"quantum_execution":false});
	Ok(Built {
		case,
		lift: Some(BuiltLift::Kvn(grid)),
		history: Some(history),
		report,
		exact_zero: false,
	})
}
fn polynomial_ode(case: &Case, max_bytes: usize) -> Result<(Arc<PolynomialOde>, Value), CfdError> {
	let product = case.polynomial_ode(PolynomialLimits {
		max_bytes,
		..PolynomialLimits::default()
	})?;
	Ok((product.ode, json!(product.evidence)))
}
fn build_carleman(case: Case, args: &Discretization) -> Result<Built, CfdError> {
	let id = case.admitted().request().id;
	let model = case.model();
	let center = case.initial_state();
	let (ode, extraction) = polynomial_ode(&case, args.max_bytes)?;
	let horizon = args.horizon(id);
	let coefficient_evidence = ode.coefficient_evidence(horizon)?;
	let (scaling, truncation_certificate) =
		select_carleman_scaling(&ode, center, horizon, &args.lift)?;
	let exact_zero = scaling.scale.is_none();
	let scale = args
		.lift
		.carleman_scale
		.unwrap_or_else(|| scaling.scale.unwrap_or(1.));

	if !scale.is_finite() || scale <= 0. {
		return Err(CfdError::InvalidInput(
			"positive finite Carleman scale required",
		));
	}
	if exact_zero {
		let report = json!({"status":"exact-zero-trajectory", "case":case.admitted().request().id,"lift":"carleman","independent_coordinates":model.dimension(),"physical_coordinates":center,"scaling_evidence":scaling,"coefficient_evidence":coefficient_evidence,"coefficient_extraction":extraction,"quantum_execution":false,"history_construction_required":false});
		return Ok(Built {
			case,
			lift: None,
			history: None,
			report,
			exact_zero: true,
		});
	}
	let hierarchy = SymmetricCarleman::new(
		ode,
		args.lift.carleman_order,
		scale,
		CarlemanLimits {
			max_dimension: args.max_dimension,
			max_entries: args.max_entries,
			max_bytes: args.max_bytes,
			..CarlemanLimits::default()
		},
	)?;
	let initial: Vec<_> = hierarchy
		.lift(center)?
		.into_iter()
		.map(|x| Complex64::new(x, 0.))
		.collect();
	let limits = SparseLimits {
		max_dimension: args.max_dimension,
		max_entries: args.max_entries,
		max_bytes: args.max_bytes,
		..SparseLimits::default()
	};
	let history = HistorySystem::assemble_dynamics(
		&hierarchy,
		&initial,
		horizon,
		args.time_cells(id),
		args.time_order,
		limits,
	)?;
	let (bound, rejection) = match history.spectral_bounds(limits) {
		Ok(b) => (
			Some(
				json!({"lower":b.lower(),"upper":b.upper(),"evidence":format!("{:?}",b.evidence())}),
			),
			None,
		),
		Err(e) => (None, Some(e.to_string())),
	};
	let report = json!({"status":"construction-only","case":case.admitted().request().id,"lift":"carleman", "representation":"all normalized symmetric monomials; degree zero is external forcing", "independent_coordinates":model.dimension(),"all_independent_coordinates_retained":true,"physical_diagnostics":case.diagnostics(),"physical_order":case.admitted().order(),"physical_cells_1d":case.admitted().request().cells,"lift_order":hierarchy.order(),"lift_dimension":hierarchy.dimension(),"physical_scale":scale,"scaling_evidence":scaling,"continuous_carleman_truncation_certificate":truncation_certificate,"explicit_scale_override":args.lift.carleman_scale,"scaling_evidence_applies_to_override":args.lift.carleman_scale.is_none(),"coefficient_evidence":coefficient_evidence,"coefficient_extraction":extraction,"theorem_convergence_certified":false,"truncation_accuracy_established":false,"exact_zero_trajectory":exact_zero,"history_dimension":history.operator().rows(),"history_nonzeros":history.operator().nnz(),"time_order":args.time_order,"time_cells":args.time_cells(id),"horizon":horizon,"spectral_bounds":bound,"spectral_bound_rejection":rejection,"normal_equations":false,"quantum_execution":false});
	Ok(Built {
		case,
		lift: Some(BuiltLift::Carleman(hierarchy)),
		history: Some(history),
		report,
		exact_zero,
	})
}
fn carleman_observables(
	model: &dyn PhysicalModel,
	hierarchy: &SymmetricCarleman,
	result: &quest_cfd::solve::SolveReport,
	time: f64,
) -> Result<Value, CfdError> {
	let final_state = result
		.solution
		.get(
			result
				.solution
				.len()
				.checked_sub(hierarchy.dimension())
				.ok_or(CfdError::Assembly("Carleman history length"))?..,
		)
		.ok_or(CfdError::Assembly("Carleman final slab"))?;
	let real: Vec<_> = final_state.iter().map(|z| z.re).collect();
	let physical = hierarchy.recover(&real)?;
	let solution_norm = result
		.solution
		.iter()
		.fold(0_f64, |sum, z| sum.hypot(z.norm()));
	let final_norm = final_state.iter().fold(0_f64, |sum, z| sum.hypot(z.norm()));
	let first_norm = final_state
		.iter()
		.zip(hierarchy.powers())
		.filter(|(_, p)| p.iter().sum::<u32>() == 1)
		.fold(0_f64, |sum, (z, _)| sum.hypot(z.norm()));
	if !solution_norm.is_finite() || solution_norm == 0. {
		return Err(CfdError::Assembly("invalid reconstructed solution norm"));
	}
	let selection = (first_norm / solution_norm).powi(2);
	Ok(
		json!({"physical_coordinates":physical,"energy":model.energy(&physical)?,"physical_scale":hierarchy.scale(),"solution_norm":solution_norm,"history_inverse_success_probability":result.success_probability,"final_time_selection_probability_given_inverse":(final_norm/solution_norm).powi(2),"degree_one_and_final_time_probability_given_inverse":selection,"combined_inverse_degree_time_probability":result.success_probability*selection,"physical_reconstruction_defect":hierarchy.physical_reconstruction_defect(time,&real)?,"lift_chain_rule_truncation_defect":hierarchy.reconstruction_defect(time,&physical)?,"imaginary_lift_norm":final_state.iter().fold(0_f64,|sum,z|sum.hypot(z.im)),"observable_recovery":"bounded full-state readout; sampling cost not certified","truncation_accuracy_established":false}),
	)
}
fn resource(
	options: &CaseOptions,
	lift: &LiftOptions,
	axis: u32,
	time: u64,
	temporal: u32,
	ancillas: usize,
	budget: String,
) -> Result<Value, CfdError> {
	let case = options.case;
	let dimensions = options.request().admit()?.dimensions();
	let request = ResourceRequest {
		local_velocity_dimension: dimensions.local_velocity,
		constraint_rank: dimensions.constraint_rank,
		configuration_coefficients_per_axis: axis,
		time_elements: time,
		temporal_coefficients: temporal,
		auxiliary_qubits: ancillas,
		statevector_budget_bytes: budget,
	};
	if lift.lift == LiftKind::Carleman {
		return Ok(
			json!({"case":case,"lift":"carleman","order":lift.carleman_order,"request":request,"estimate":estimate_carleman(&request,lift.carleman_order)?,"all_independent_coordinates_retained":true,"truncation_accuracy_established":false,"ancillas":"caller-supplied allowance, not a constructed encoding"}),
		);
	}
	let (decimal_estimate, decimal_rejection) = match estimate(&request) {
		Ok(value) => (Some(value), None),
		Err(error) => (None, Some(error.to_string())),
	};
	Ok(
		json!({"case":case,"request":request,"estimate":decimal_estimate,"decimal_expansion_rejection":decimal_rejection,"symbolic_estimate":estimate_symbolic(&request)?,"all_independent_coordinates_retained":true,"ancillas":"caller-supplied explicit allowance; requires encoding-specific verification"}),
	)
}
fn resource_build(
	options: &CaseOptions,
	args: &Discretization,
	costs: &ConstructedOptions,
) -> Result<Value, CfdError> {
	let started = std::time::Instant::now();
	let Built {
		case,
		lift,
		history,
		report: construction,
		exact_zero,
	} = build(options, args)?;
	let physical_dimension = case.model().dimension();
	drop(case);
	drop(lift);
	let build_seconds = started.elapsed().as_secs_f64();
	if exact_zero {
		return Ok(
			json!({"status":"zero-rhs-no-circuit","construction":construction,"quantum_execution":false,"all_independent_coordinates_retained":true,"physical_coordinates":physical_dimension,"history_build_seconds":build_seconds}),
		);
	}
	let history = history.ok_or(CfdError::Assembly("missing resource history"))?;
	let dimension = history.configuration_dimension();
	let last_node = history
		.operator()
		.rows()
		.checked_sub(dimension)
		.ok_or(CfdError::InvalidInput("resource temporal selection"))?;
	// A real bounded index recipe, deliberately not a physical-coordinate reconstruction.
	let query = |index: usize| {
		Ok((
			index >= last_node,
			f64::from(u8::from(index.is_multiple_of(dimension))),
		))
	};
	let observation = if let Some(error) = costs.sample_error {
		Some(ObservationResourceRequest {
			sampling: SamplingRequest {
				range: DiagonalRange::new(0., 1.)?,
				absolute_error: error,
				failure_probability: costs.sample_failure,
				joint_success_lower_bound: costs.joint_success_lower_bound.ok_or(
					CfdError::InvalidInput("joint sampling probability premise required"),
				)?,
				success_bound_provenance: costs.success_provenance.as_deref().ok_or(
					CfdError::InvalidInput("sampling probability provenance required"),
				)?,
				max_selected_shots: costs.max_selected_shots,
				max_attempted_shots: costs.max_attempted_shots,
				max_provenance_bytes: 4096,
				systematic_bias_bound: costs.systematic_bias_bound,
			},
			description: "conditional normalized population of first lifted/configuration basis coordinate in last stored temporal node; not physical-coordinate reconstruction",
			retained_bytes: 0,
			scratch_bytes: 0,
			selection_query_work: 1,
			observable_query_work: 2,
			max_validation_work: 1_000_000_000,
			query: &query,
		})
	} else {
		None
	};
	let result = constructed_history_resources(
		&history,
		ConstructedResourceLimits {
			max_bytes: args.max_bytes,
			max_matching_work: costs.matching_work,
			max_count_work: costs.count_work,
			max_gates_per_orientation: costs.gates_per_orientation,
			..ConstructedResourceLimits::default()
		},
		costs.inverse_plan.then_some(InverseResourceRequest {
			approximation_tolerance: costs.approximation_tolerance,
			max_degree: costs.max_degree,
			max_synthesis_work: costs.synthesis_work,
			..InverseResourceRequest::default()
		}),
		observation,
	)?;
	Ok(
		json!({"schema":"quest-cfd-constructed-resources-v1","construction":construction,"resources":result,"physical_coordinates":physical_dimension,"all_independent_coordinates_retained":true,"history_build_seconds":build_seconds,"history_build_peak_bytes":null,"history_build_memory_scope":"existing bounded stored physical/lift/CSR construction; no end-to-end physical-builder capacity telemetry", "quantum_execution":false,"equal_accuracy_comparison":false}),
	)
}
fn solve_built(
	built: Built,
	horizon: f64,
	solve_budget: SolveBudget,
	backend: SolveBackend,
	reference_spectral_bound: bool,
) -> Result<Value, CfdError> {
	let Built {
		case,
		lift,
		history,
		report: construction,
		exact_zero,
	} = built;
	if exact_zero {
		return Ok(
			json!({"status":"exact-zero-trajectory","quantum_execution":false,"physical_coordinates":vec![0.;case.model().dimension()],"construction":construction}),
		);
	}
	let history = history.ok_or(CfdError::Assembly("missing history"))?;
	let lift = lift.ok_or(CfdError::Assembly("missing lift"))?;

	let (mut result, reference_spectrum) = if reference_spectral_bound {
		let (result, evidence) = solve_history_with_reference_spectrum(
			&history,
			solve_budget,
			backend,
			quest_cfd::history_spectrum::ReferenceSpectrumBudget::default(),
		)?;
		(result, Some(evidence))
	} else {
		(
			solve_history_with_backend(&history, solve_budget, backend)?,
			None,
		)
	};
	result.retained_physical_coordinates = Some(case.model().dimension());

	let observables = match &lift {
		BuiltLift::Kvn(grid) => {
			let final_state = result
				.solution
				.get(result.solution.len().saturating_sub(grid.dimension())..)
				.ok_or(CfdError::Assembly("final history slice"))?;
			json!(grid.observables(final_state, |x| case.model().energy(x))?)
		}
		BuiltLift::Carleman(hierarchy) => {
			carleman_observables(case.model(), hierarchy, &result, horizon)?
		}
	};
	Ok(
		json!({"construction":construction,"solve":result,"reference_spectrum":reference_spectrum,"final_observables":observables,"physical_convergence_established":false}),
	)
}

fn run(command: Command) -> Result<Value, CfdError> {
	let (options, can_certify) = match &command {
		Command::Reference { lift, .. } => (lift, true),
		Command::Estimate { lift, .. } => (lift, false),
		Command::Build { discretization, .. }
		| Command::Solve { discretization, .. }
		| Command::ResourceBuild { discretization, .. } => (&discretization.lift, true),
	};
	if options.certify_carleman && (options.lift != LiftKind::Carleman || !can_certify) {
		return Err(CfdError::InvalidInput(
			"--certify-carleman requires --lift carleman with reference, build or solve; estimates do not certify truncation",
		));
	}
	match command {
		Command::Reference {
			case,
			lift,
			dt,
			steps,
			max_classical_work,
		} => reference(&case, &lift, dt, steps, max_classical_work),
		Command::Build {
			case,
			discretization,
		} => Ok(build(&case, &discretization)?.report),
		Command::ResourceBuild {
			case,
			discretization,
			resources,
		} => resource_build(&case, &discretization, &resources),
		Command::Estimate {
			case,
			lift,
			configuration_coefficients,
			time_elements,
			temporal_coefficients,
			auxiliary_qubits,
			statevector_budget,
		} => resource(
			&case,
			&lift,
			configuration_coefficients,
			time_elements,
			temporal_coefficients,
			auxiliary_qubits,
			statevector_budget,
		),
		Command::Solve {
			case,
			discretization,
			residual,
			max_degree,
			max_state_query_work,
			no_certify,
			reference_spectral_bound,
			backend,
			rhs_preparation,
		} => {
			let built = build(&case, &discretization)?;
			let solve_budget = SolveBudget {
				max_bytes: discretization.max_bytes,
				max_degree,
				max_state_query_work,
				relative_residual: residual,
				certify: !no_certify,
				rhs_preparation,
			};
			solve_built(
				built,
				discretization.horizon(case.case),
				solve_budget,
				backend,
				reference_spectral_bound,
			)
		}
	}
}
fn main() -> std::process::ExitCode {
	let result = run(Cli::parse().command);
	let (report, status) = match result {
		Ok(value) => (value, std::process::ExitCode::SUCCESS),
		Err(error) => (
			json!({"status":"rejected-or-failed","quantum_solution_claimed":false,"reason":error.to_string()}),
			std::process::ExitCode::FAILURE,
		),
	};
	match serde_json::to_string_pretty(&report) {
		Ok(text) => println!("{text}"),
		Err(error) => {
			eprintln!("report serialization failed: {error}");
			return std::process::ExitCode::FAILURE;
		}
	}
	status
}
