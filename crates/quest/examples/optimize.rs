//! Price bounded optimization using the actual register deployment.
use quest::{
	ApproximationMode, BeamOptions, CostProfile, Environment, Gate, OptimizationLimits,
	OptimizationOptions, OptimizationTarget, Optimizer, OptimizerInput, QuantumRegionBuilder,
	QubitCount,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let environment = Environment::builder().build()?;
	let mut register = environment.state_vector(QubitCount::new(2)?)?;
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	let target = OptimizationTarget::once(
		register.deployment().compiler_snapshot()?,
		CostProfile::NativeV2(quest::NativeWeights::default()),
	)?;
	let options = OptimizationOptions::new(
		target.clone(),
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let outcome =
		Optimizer::from_region(builder.finish()?, &[], options)?.search(BeamOptions::default())?;
	println!(
		"status={:?}, evidence={:?}, rounding={:?}, budget={:?}",
		outcome.stop_reason(),
		outcome.evidence(),
		outcome.rounding(),
		outcome.budget()
	);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return Err("unexpected optimizer input kind".into());
	};
	// ANCHOR: forecast
	let plan = bound.plan()?;
	let ledger = quest::BudgetLedger::new(OptimizationLimits::default());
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
	let mut prepared = environment.prepare(
		quest::Program::from_bound_region(plan.into_region())?
			.verify()?
			.lower()?
			.plan()?,
	)?;
	register.init_zero()?;
	prepared.run(&mut register, &quest::RunInputs::default())?;
	println!("amplitude |01>: {:?}", register.amplitude(1)?);
	Ok(())
}
