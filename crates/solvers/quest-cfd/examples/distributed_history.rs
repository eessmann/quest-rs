//! Streamed Burgers/Carleman temporal history; no stored history/reference fallback.
use clap::Parser;
use quest::{
	MemoryBudget,
	collective::{CollectiveEnvironment, MpiRuntime},
};
use quest_cfd::{
	cases::{CaseId, CaseRequest},
	histories::distributed_history::{
		DistributedHistoryLimits, DistributedHistoryOutcome, prepare_history_inverse,
	},
	histories::stream_history::HistoryStreamLimits,
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	lift::{CarlemanDegreeOne, LiftAdapter, LiftKind, LiftLimits, LiftOutcome, LiftRequest},
	readout::probability_observation::HistoryProjection,
};
use quest_qsvt::reciprocal::{SpectralBounds, SpectralEvidence};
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
	let request = LiftRequest {
		carleman_order: Some(args.lift_order),
		carleman_scale: Some(0.1),
		..LiftRequest::new(LiftKind::Carleman)
	};
	let grid = TemporalGrid::new(
		args.horizon,
		args.slabs,
		TemporalOrder::try_from(args.temporal_order)?,
	)?;
	let LiftOutcome::Lifted(lift) = request.admit()?.lift(&case, &grid, LiftLimits::default())?
	else {
		return Err("the Burgers initial state is not at rest".into());
	};
	let LiftAdapter::Carleman(carleman) = lift.adapter() else {
		return Err("a Carleman request gave another lift".into());
	};
	let recipe = lift.streamed_history(HistoryStreamLimits::default())?;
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
	let outcome = prepare_history_inverse(&env, &recipe, lift.initial(), &spectrum, limits)?;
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
		&CarlemanDegreeOne::sum(carleman.layout(), carleman.scale())?,
	)?;
	if comm.rank() == 0 {
		println!("physical/lifted source preparation seconds: {source_seconds}");
		println!("streamed Carleman source: {:?}", recipe.resources());
		println!("lifted initial state: {:?}", lift.initial().costs());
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
