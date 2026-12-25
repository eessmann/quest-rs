//! Run bounded optional workers with independent parent certificates.
use quest::{
	BeamOptions, CostProfile, Environment, Gate, QuantumRegionBuilder, QubitCount, TargetOptimizer,
	TargetOptions, certified, optimizer,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let path = std::env::args_os()
		.nth(1)
		.ok_or("pass the optimizer worker executable path")?;
	let client = optimizer::Client::new(path, optimizer::WorkerLimits::default())?;
	let environment = Environment::builder().build()?;
	let mut register = environment.state_vector(QubitCount::new(1)?)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	for gate in [Gate::H, Gate::X, Gate::H] {
		builder.gate(gate, &[q], &[])?;
	}
	let bound = builder.finish()?.bind(&[])?;
	let target = register
		.optimization_target_with(1, CostProfile::NativeV2(quest::NativeWeights::default()))?;
	let options = TargetOptions::default_for(target);
	let outcome = TargetOptimizer::from_bound(bound, options)?.search_with_workers(
		BeamOptions::new(1, 1, 8, 2)?,
		&client,
		0,
		certified::Limits::default(),
	)?;
	println!(
		"status={:?}, claim={:?}",
		outcome.stop_reason(),
		outcome.claim()
	);
	if let Some(report) = outcome.report().beam() {
		println!(
			"request slots={}, exact certificates={}, MITM={:?}",
			report.worker_requests(),
			report.exact_regions().len(),
			report.exact_mitm_statuses()
		);
	}
	let mut prepared = environment.prepare(outcome)?;
	register.init_plus()?;
	prepared.run(&mut register, &quest::RunInputs::default())?;
	println!(
		"amplitudes: {:?}, {:?}",
		register.amplitude(0)?,
		register.amplitude(1)?
	);
	Ok(())
}
