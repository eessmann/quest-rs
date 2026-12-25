//! Research workflows: execution reports never promote resource estimates into solved cases.
use clap::{
	Args, Parser, Subcommand,
	builder::{PossibleValuesParser, TypedValueParser as _},
};
use quest_cfd::{
	CfdError,
	cases::{AdmittedCase, Case, CaseId, CaseRequest, ReferenceRequest},
	geometry::cylinder::CylinderMesh,
	histories::history::HistorySystem,
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	lift::{
		EnsembleKind, EstimateAllowances, Lift, LiftKind, LiftLimits, LiftOutcome, LiftRequest,
		ReadoutTime, ZeroTrajectory,
	},
	readout::coordinate_values::BasisIndicator,
	readout::probability_observation::{HistoryProjection, SamplingRequest},
	resources::constructed::{
		ConstructedResourceLimits, InverseResourceRequest, ObservationResourceRequest,
		constructed_history_resources,
	},
	solve::{
		RhsPreparation, SolveBackend, SolveBudget, solve_history_with_backend,
		solve_history_with_reference_spectrum,
	},
};
use quest_numerics::SparseLimits;
use serde_json::{Value, json};

#[derive(Parser)]
#[command(about = "Full-DG CFD / KvN / global QSVT research example", version)]
struct Cli {
	#[command(subcommand)]
	command: Command,
}
#[derive(Subcommand)]
enum Command {
	/// Integrate the identical complete physical DG system classically, and `--lift`'s own linear
	/// system beside it.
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
	/// Lift the case and assemble its stored global causal history.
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
	/// Exact accounting of a lift's history; assembles nothing.
	Estimate {
		#[command(flatten)]
		case: CaseOptions,
		#[command(flatten)]
		lift: LiftOptions,
		#[arg(long, default_value_t = 10)]
		slabs: u64,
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
}
/// The lift's request, flag by flag; it decides which ones a lift takes.
#[derive(Clone, Args)]
struct LiftOptions {
	#[arg(
		long,
		value_parser = PossibleValuesParser::new(LiftKind::ALL.map(LiftKind::name))
			.try_map(|name| name.parse::<LiftKind>())
	)]
	lift: Option<LiftKind>,
	/// What the lift transports; by default a sampled ensemble for kvn, and a point for carleman.
	#[arg(
		long,
		value_parser = PossibleValuesParser::new(EnsembleKind::ALL.map(EnsembleKind::name))
			.try_map(|name| name.parse::<EnsembleKind>())
	)]
	ensemble: Option<EnsembleKind>,
	/// Comma-separated coordinates of the point or of the ensemble's centre; by default the
	/// case's initial state.
	#[arg(long, value_delimiter = ',', allow_hyphen_values = true)]
	center: Option<Vec<f64>>,
	/// Half the width of a sampled ensemble's grid.
	#[arg(long)]
	configuration_extent: Option<f64>,
	/// Cells on each axis of a sampled ensemble's grid.
	#[arg(long)]
	configuration_cells: Option<usize>,
	/// Nodal order of a sampled ensemble's grid.
	#[arg(long)]
	configuration_order: Option<usize>,
	/// Radius of a sampled ensemble's bump on each axis.
	#[arg(long)]
	regularization_width: Option<f64>,
	/// Greatest monomial degree of a Carleman lift.
	#[arg(long)]
	carleman_order: Option<usize>,
	/// Explicit experimental physical scale; no theorem certificate is implied.
	#[arg(long)]
	carleman_scale: Option<f64>,
	/// Require an interval-checked continuous Carleman truncation bound for the recorded ODE.
	#[arg(long)]
	certify_carleman: bool,
}
impl LiftOptions {
	fn request(&self) -> LiftRequest {
		LiftRequest {
			kind: self.lift.unwrap_or_default(),
			ensemble: self.ensemble,
			center: self.center.clone(),
			configuration_extent: self.configuration_extent,
			configuration_cells: self.configuration_cells,
			configuration_order: self.configuration_order,
			regularization_width: self.regularization_width,
			carleman_order: self.carleman_order,
			carleman_scale: self.carleman_scale,
			certify_carleman: self.certify_carleman,
		}
	}
	/// The request, or none when no lift is named and no other lift flag is given.
	fn optional_request(&self) -> Result<Option<LiftRequest>, CfdError> {
		let request = self.request();
		if self.lift.is_some() {
			return Ok(Some(request));
		}
		request.given().next().map_or(Ok(None), |parameter| {
			Err(CfdError::InvalidParameter {
				parameter,
				requirement: "needs --lift".into(),
			})
		})
	}
}
/// The command-line flag of a request's field, or both flags of a field that takes two.
fn flag(field: &str) -> String {
	match field {
		"amplitude" => "--initial-amplitude".into(),
		"order" => "--physical-order".into(),
		"cylinder" => "--cylinder-sectors or --cylinder-layers".into(),
		"relative_residual" => "--residual".into(),
		"statevector_budget_bytes" => "--statevector-budget".into(),
		field => format!("--{}", field.replace('_', "-")),
	}
}
#[derive(Clone, Args)]
struct Discretization {
	#[command(flatten)]
	lift: LiftOptions,
	#[arg(long)]
	horizon: Option<f64>,
	#[arg(long)]
	slabs: Option<usize>,
	#[arg(long, default_value_t = 1)]
	temporal_order: usize,
	#[arg(long, default_value_t = LiftLimits::default().max_dimension)]
	max_dimension: usize,
	#[arg(long, default_value_t = LiftLimits::default().max_entries)]
	max_entries: usize,
	#[arg(long, default_value_t = LiftLimits::default().max_bytes)]
	max_bytes: usize,
}
impl Discretization {
	fn temporal_grid(&self, case: &AdmittedCase) -> Result<TemporalGrid, CfdError> {
		let defaults = case.history_defaults();
		TemporalGrid::new(
			self.horizon.unwrap_or(defaults.horizon),
			self.slabs.unwrap_or(defaults.slabs),
			TemporalOrder::try_from(self.temporal_order)?,
		)
	}
	const fn lift_limits(&self) -> LiftLimits {
		LiftLimits {
			max_dimension: self.max_dimension,
			max_entries: self.max_entries,
			max_bytes: self.max_bytes,
		}
	}
	fn history_limits(&self) -> SparseLimits {
		SparseLimits {
			max_dimension: self.max_dimension,
			max_entries: self.max_entries,
			max_bytes: self.max_bytes,
			..SparseLimits::default()
		}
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
	let lift = lift
		.optional_request()?
		.map(|request| request.admit())
		.transpose()?;
	let defaults = admitted.reference_defaults();
	let request = ReferenceRequest {
		dt: dt.unwrap_or(defaults.dt),
		steps: steps.unwrap_or(defaults.steps),
		max_work: max_classical_work.unwrap_or(defaults.max_work),
	};
	let case = admitted.assemble()?;
	let reference = case.reference(request)?;
	let lifted = lift
		.map(|lift| {
			// The lifted reference reads the horizon alone, so one slab stands for any history.
			let grid = TemporalGrid::new(reference.time, 1, TemporalOrder::Dg1)?;
			Ok::<_, CfdError>(match lift.lift(&case, &grid, LiftLimits::default())? {
				LiftOutcome::ExactZero(zero) => zero_report(&case, &zero),
				LiftOutcome::Lifted(lift) => {
					json!({"lift":lift.evidence(),"comparison":lift.lifted_reference(request)?})
				}
			})
		})
		.transpose()?;
	Ok(
		json!({"status":"classical-reference-executed","benchmark_convergence_established":false,"quantum_execution":false,"reference":reference,"lifted_reference":lifted}),
	)
}
/// The trajectory stays at zero, so there is no history to build, solve or count.
fn zero_report(case: &Case, zero: &ZeroTrajectory) -> Value {
	json!({"status":"exact-zero-trajectory","case":case.admitted().request().id,"physical_coordinates":vec![0.;zero.physical_dimension],"evidence":zero.evidence,"history_construction_required":false,"quantum_execution":false})
}
/// Lift the case, assemble the stored history, and hand both on with their construction report.
fn with_history(
	options: &CaseOptions,
	args: &Discretization,
	then: impl FnOnce(Lift<'_>, HistorySystem, Value) -> Result<Value, CfdError>,
) -> Result<Value, CfdError> {
	let admitted = options.request().admit()?;
	let lift = args.lift.request().admit()?;
	let grid = args.temporal_grid(&admitted)?;
	let case = admitted.assemble()?;
	let lift = match lift.lift(&case, &grid, args.lift_limits())? {
		LiftOutcome::ExactZero(zero) => return Ok(zero_report(&case, &zero)),
		LiftOutcome::Lifted(lift) => lift,
	};
	let limits = args.history_limits();
	let history = lift.stored_history(limits)?;
	let (bounds, rejection) = match history.spectral_bounds(limits) {
		Ok(bounds) => (
			Some(
				json!({"lower":bounds.lower(),"upper":bounds.upper(),"evidence":format!("{:?}",bounds.evidence())}),
			),
			None,
		),
		Err(error) => (None, Some(error.to_string())),
	};
	let layout = history.layout();
	let construction = json!({"status":"construction-only","case":case.admitted().request().id,"physical_order":case.admitted().order(),"physical_diagnostics":case.diagnostics(),"lift":lift.evidence(),"history_dimension":layout.dimension(),"history_nonzeros":history.operator().nnz(),"temporal_order":layout.order().degree(),"slabs":layout.slabs(),"horizon":layout.horizon(),"spectral_bounds":bounds,"spectral_bound_rejection":rejection,"normal_equations":false,"quantum_execution":false});
	then(lift, history, construction)
}
fn estimate(
	options: &CaseOptions,
	lift: &LiftOptions,
	allowances: &EstimateAllowances,
) -> Result<Value, CfdError> {
	let dimensions = options.request().admit()?.dimensions();
	let estimate = lift.request().admit()?.estimate(dimensions, allowances)?;
	Ok(
		json!({"case":options.case,"allowances":allowances,"estimate":estimate,"all_independent_coordinates_retained":true,"ancillas":"caller-supplied explicit allowance, not a constructed encoding","quantum_execution":false}),
	)
}
fn resource_build(
	options: &CaseOptions,
	args: &Discretization,
	costs: &ConstructedOptions,
) -> Result<Value, CfdError> {
	let started = std::time::Instant::now();
	with_history(options, args, |lift, history, construction| {
		let physical_dimension = lift.evidence().physical_dimension;
		drop(lift);
		let build_seconds = started.elapsed().as_secs_f64();
		let layout = history.layout();
		// One basis coordinate's population, deliberately not a physical-coordinate recovery.
		let population = BasisIndicator::new(layout.configuration_dimension(), 0)?;
		let observation = if let Some(error) = costs.sample_error {
			Some(ObservationResourceRequest {
				sampling: SamplingRequest {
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
				description: "conditional normalized population of first lifted/configuration basis coordinate in last stored temporal node; not moment recovery",
				selection: HistoryProjection::TemporalNode(layout.final_node()),
				observable: &population,
				max_validation_work: 1_000_000_000,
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
			json!({"schema":"quest-cfd-constructed-resources-v3","construction":construction,"resources":result,"physical_coordinates":physical_dimension,"all_independent_coordinates_retained":true,"history_build_seconds":build_seconds,"history_build_peak_bytes":null,"history_build_memory_scope":"existing bounded stored physical/lift/CSR construction; no end-to-end physical-builder capacity telemetry", "quantum_execution":false,"equal_accuracy_comparison":false}),
		)
	})
}
fn solve(
	options: &CaseOptions,
	args: &Discretization,
	budget: SolveBudget,
	backend: SolveBackend,
	reference_spectral_bound: bool,
) -> Result<Value, CfdError> {
	with_history(options, args, |lift, history, construction| {
		let (mut result, reference_spectrum) = if reference_spectral_bound {
			let (result, evidence) = solve_history_with_reference_spectrum(
				&history,
				budget,
				backend,
				quest_cfd::histories::history_spectrum::ReferenceSpectrumBudget::default(),
			)?;
			(result, Some(evidence))
		} else {
			(solve_history_with_backend(&history, budget, backend)?, None)
		};
		result.retained_physical_coordinates = Some(lift.evidence().physical_dimension);
		let readout = lift.read(
			ReadoutTime::Node(history.layout().final_node()),
			&result.solution,
		)?;
		Ok(
			json!({"construction":construction,"solve":result,"reference_spectrum":reference_spectrum,"final_readout":readout,"physical_convergence_established":false}),
		)
	})
}

fn run(command: Command) -> Result<Value, CfdError> {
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
		} => with_history(&case, &discretization, |_, _, construction| {
			Ok(construction)
		}),
		Command::ResourceBuild {
			case,
			discretization,
			resources,
		} => resource_build(&case, &discretization, &resources),
		Command::Estimate {
			case,
			lift,
			slabs,
			temporal_coefficients,
			auxiliary_qubits,
			statevector_budget,
		} => estimate(
			&case,
			&lift,
			&EstimateAllowances {
				slabs,
				temporal_coefficients,
				auxiliary_qubits,
				statevector_budget_bytes: statevector_budget,
			},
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
			let budget = SolveBudget {
				max_bytes: discretization.max_bytes,
				max_degree,
				max_state_query_work,
				relative_residual: residual,
				certify: !no_certify,
				rhs_preparation,
			};
			solve(
				&case,
				&discretization,
				budget,
				backend,
				reference_spectral_bound,
			)
		}
	}
}
/// Why a command failed, in the command line's own words.
fn reason(error: &CfdError) -> String {
	match error {
		CfdError::InapplicableLiftParameter {
			lift,
			ensemble,
			parameter,
		} => format!(
			"the {lift} lift of a {ensemble} ensemble takes no {}",
			flag(parameter)
		),
		CfdError::InapplicableParameter { case, parameter } => {
			format!("case {case} takes no {}", flag(parameter))
		}
		CfdError::InvalidParameter {
			parameter,
			requirement,
		} => format!("{} {requirement}", flag(parameter)),
		error => error.to_string(),
	}
}
fn main() -> std::process::ExitCode {
	let result = run(Cli::parse().command);
	let (report, status) = match result {
		Ok(value) => (value, std::process::ExitCode::SUCCESS),
		Err(error) => (
			json!({"status":"rejected-or-failed","quantum_solution_claimed":false,"reason":reason(&error)}),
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
