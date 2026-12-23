//! Streamed Burgers/Carleman temporal history; no stored history/reference fallback.
use clap::Parser;
use quest::{
	MemoryBudget,
	collective::{CollectiveEnvironment, MpiRuntime},
};
use quest_cfd::{
	CfdError,
	carleman_recipe::{CarlemanRecipeLimits, StatelessCarleman},
	cases::{CaseId, CaseRequest},
	coordinate_values::{AmplitudeRecipe, CoordinateObservable, DataIdentity, QueryCosts},
	distributed_history::{
		DistributedHistoryLimits, DistributedHistoryOutcome, prepare_history_inverse,
	},
	probability_observation::{DiagonalRange, HistoryProjection},
	stream_history::{HistoryStreamLimits, TemporalHistoryRecipe},
	temporal_layout::{TemporalGrid, TemporalOrder},
};
use quest_numerics::Complex64;
use quest_qsvt::reciprocal::{SpectralBounds, SpectralEvidence};
/// The complete Carleman lift of one physical state.
struct LiftedState<'a> {
	hierarchy: &'a StatelessCarleman,
	state: &'a [f64],
}
/// The hierarchy's shape and scale, as hashed words.
fn hierarchy_words(hierarchy: &StatelessCarleman) -> [u64; 3] {
	let count = |count| u64::try_from(count).unwrap_or(u64::MAX);
	[
		count(hierarchy.dimension()),
		count(hierarchy.physical_dimension()),
		hierarchy.scale().to_bits(),
	]
}
impl AmplitudeRecipe for LiftedState<'_> {
	fn dimension(&self) -> usize {
		self.hierarchy.dimension()
	}
	fn costs(&self) -> QueryCosts {
		let resources = self.hierarchy.resources();
		QueryCosts {
			retained_bytes: size_of_val(self.state),
			query_bytes: resources.query_bytes,
			query_work: self
				.state
				.len()
				.saturating_mul(8)
				.saturating_add(resources.index_work),
		}
	}
	fn identity(&self) -> DataIdentity {
		DataIdentity::hasher("example-lifted-state")
			.words(hierarchy_words(self.hierarchy))
			.words(self.state.iter().map(|value| value.to_bits()))
			.finish()
	}
	fn amplitude(&self, index: usize) -> Result<Complex64, CfdError> {
		Ok(self.hierarchy.lift_entry(index, self.state)?.into())
	}
}
/// The unscaled physical coordinates' sum: the lift puts its degree-one rows first.
struct DegreeOneSum<'a> {
	hierarchy: &'a StatelessCarleman,
	range: DiagonalRange,
}
impl CoordinateObservable for DegreeOneSum<'_> {
	fn dimension(&self) -> usize {
		self.hierarchy.dimension()
	}
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: size_of::<Self>(),
			query_bytes: 0,
			query_work: 2,
		}
	}
	fn selection_work(&self) -> usize {
		1
	}
	fn identity(&self) -> DataIdentity {
		DataIdentity::hasher("example-degree-one-sum")
			.words(hierarchy_words(self.hierarchy))
			.finish()
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError> {
		if index >= self.dimension() {
			return Err(CfdError::InvalidInput("lifted row index"));
		}
		Ok((index < self.hierarchy.physical_dimension()).then_some(self.hierarchy.scale()))
	}
}
#[derive(Parser)]
struct Args {
	#[arg(long, default_value_t = 2)]
	physical_cells: u32,
	#[arg(long, default_value_t = 1)]
	lift_order: usize,
	#[arg(long, default_value_t = 1)]
	slabs: usize,
	#[arg(long, default_value_t = 1)]
	temporal_order: usize,
	#[arg(long, default_value_t = 0.01)]
	horizon: f64,
	/// Explicit caller premise for this exact complete lifted temporal matrix.
	#[arg(long)]
	spectral_lower: f64,
	/// Explicit caller premise; no dense reference is run by this executable.
	#[arg(long)]
	spectral_upper: f64,
	#[arg(long, default_value_t = 2047)]
	max_degree: usize,
	#[arg(long, default_value_t = 1e-3)]
	approximation_tolerance: f64,
	#[arg(long, default_value_t = false)]
	uncertified_phases: bool,
	/// Forward repetitions on the same prepared owner, with literal adjoints between them.
	#[arg(long, default_value_t = 1)]
	inverse_repetitions: usize,
}
#[allow(
	clippy::too_many_lines,
	reason = "Complete small executable workflow with explicit receipts"
)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
	let args = Args::parse();
	if args.inverse_repetitions == 0 {
		return Err("inverse repetitions must be positive".into());
	}
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(MemoryBudget::new(32 * 1024 * 1024))
		.build()?;
	let source_started = std::time::Instant::now();
	let case = CaseRequest {
		cells: Some(args.physical_cells),
		amplitude: Some(0.001),
		..CaseRequest::new(CaseId::Burgers)
	}
	.admit()?
	.assemble()?;
	let initial = case.initial_state().to_vec();
	let hierarchy = StatelessCarleman::new(
		case.polynomial_ode(mathcore::multivariate::PolynomialLimits::default())?
			.ode,
		args.lift_order,
		0.1,
		CarlemanRecipeLimits::default(),
	)?;
	drop(case);
	let recipe = TemporalHistoryRecipe::new(
		&hierarchy,
		&TemporalGrid::new(
			args.horizon,
			args.slabs,
			TemporalOrder::try_from(args.temporal_order)?,
		)?,
		HistoryStreamLimits::default(),
	)?;
	let source_seconds = source_started.elapsed().as_secs_f64();
	let spectrum=SpectralBounds::new(args.spectral_lower,args.spectral_upper,SpectralEvidence::CallerPremise{description:"command-line premise for the complete Burgers/Carleman temporal history; independently validate before use".into()})?;
	let defaults = DistributedHistoryLimits::default();
	let limits = DistributedHistoryLimits {
		max_degree: args.max_degree,
		approximation_tolerance: args.approximation_tolerance,
		certification: if args.uncertified_phases {
			None
		} else {
			defaults.certification
		},
		..defaults
	};
	let outcome = prepare_history_inverse(
		&env,
		&recipe,
		&LiftedState {
			hierarchy: &hierarchy,
			state: &initial,
		},
		&spectrum,
		limits,
	)?;
	let DistributedHistoryOutcome::Prepared(mut prepared) = outcome else {
		if comm.rank() == 0 {
			println!("zero RHS: no normalized state, inverse production or quantum mutation");
		}
		return Ok(());
	};
	let mut state = env.state_vector_local(prepared.qubit_count())?;
	prepared.initialize_rhs(&mut state)?;
	for repetition in 0..args.inverse_repetitions {
		prepared.apply_inverse(&mut state, false)?;
		if repetition != args.inverse_repetitions.saturating_sub(1) {
			prepared.apply_inverse(&mut state, true)?;
		}
	}
	let reduction = prepared.reduce_observable(
		&state,
		HistoryProjection::TemporalNode(recipe.layout().final_node()),
		&DegreeOneSum {
			hierarchy: &hierarchy,
			range: DiagonalRange::new(hierarchy.scale(), hierarchy.scale())?,
		},
	)?;
	if comm.rank() == 0 {
		println!("physical/stateless source preparation seconds: {source_seconds}");
		println!("stateless Carleman source: {:?}", hierarchy.resources());
		println!(
			"streamed CPU/MPI inverse; caller spectral premise; finite Carleman order; no CFD convergence certificate"
		);
		println!("{:?}", prepared.report());
		println!(
			"final-time degree-one observable (mass-weighted physical coordinate sum): {reduction:?}"
		);
	}
	Ok(())
}
