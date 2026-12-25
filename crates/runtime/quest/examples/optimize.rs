//! Price bounded optimization using the actual register deployment.
use quest::{
	CostProfile, Environment, Gate, PortableOptimize, QuantumRegionBuilder, QubitCount,
	TargetOptimize,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let environment = Environment::builder().build()?;
	let mut register = environment.state_vector(QubitCount::new(2)?)?;
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;

	// Pre-bind deployment-free portable rewrite.
	let portable = builder.finish()?.optimize_portable()?;
	let bound = portable.into_value().bind(&[])?;

	// Post-bind target optimization against the actual allocated register deployment.
	let target = register
		.optimization_target_with(1, CostProfile::NativeV2(quest::NativeWeights::default()))?;
	let outcome = bound.clone().optimize_for(&target)?;
	println!(
		"status={:?}, claim={:?}, budget={:?}",
		outcome.stop_reason(),
		outcome.claim(),
		outcome.budget()
	);
	// ANCHOR: forecast
	let plan = bound.plan()?;
	let ledger = quest::BudgetLedger::new(quest::OptimizationLimits::default());
	let forecast = target.forecast(&plan, &ledger)?;
	let score = target.native_score(&forecast)?;
	println!(
		"preparation={}, known per run={}, known total={}, opaque communication={}",
		score.preparation(),
		score.known_per_execution(),
		score.known_total(),
		score.opaque().is_some(),
	);
	// ANCHOR_END: forecast
	let mut prepared = environment.prepare(outcome)?;
	register.init_zero()?;
	prepared.run(&mut register, &quest::RunInputs::default())?;
	println!("amplitude |01>: {:?}", register.amplitude(1)?);
	Ok(())
}
