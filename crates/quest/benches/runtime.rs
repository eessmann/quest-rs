//! Preparation and warm execution are distinct measurements. Failed samples abort the run.
#[path = "runtime/reuse.rs"]
mod reuse;
use criterion::{BatchSize, Criterion};
use quest::{
	Angle, BudgetLedger, Control, ControlState, CostProfile, Environment, Gate, OptimizationLimits,
	OptimizationTarget, Program, QuantumRegionBuilder, QubitCount, RunInputs, TerminalOptions,
	TerminalPasses, TerminalStatus, circuit,
};
use std::{
	hint::black_box,
	time::{Duration, Instant},
};

#[expect(
	clippy::panic,
	reason = "A failed sample must stop the benchmark immediately"
)]
fn checked<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
	match result {
		Ok(value) => value,
		Err(error) => panic!("Runtime benchmark failed: {error}"),
	}
}

/// Time one prepared run from the same plus state on the default CPU deployment.
/// Compare one signed control (fusion) with a signed pair (keep the input).
fn cost_execution(
	criterion: &mut Criterion,
	environment: &Environment,
	pair: bool,
) -> Result<(), Box<dyn std::error::Error>> {
	let mut wires = [0, 1, 2, 3, 4, 5];
	let width = QubitCount::new(wires.len())?;
	let mut register = environment.state_vector(width)?;
	let target = OptimizationTarget::once(
		register.deployment().compiler_snapshot()?,
		CostProfile::NativeV2(quest::NativeWeights::default()),
	)?;
	let mut builder = QuantumRegionBuilder::new(width.get(), 0)?;
	for group in 0..12 {
		let [wire, zero, one, ..] = wires;
		let q = builder.qubit(wire)?;
		let [negative, positive] = [
			Control::new(builder.qubit(zero)?, ControlState::Zero),
			Control::new(builder.qubit(one)?, ControlState::One),
		];
		let controls = match (pair, group % 2) {
			(true, _) => &[negative, positive][..],
			(false, 0) => &[negative][..],
			(false, _) => &[positive][..],
		};
		builder.gate(Gate::Ry(Angle::radians(0.23)?), &[q], controls)?;
		builder.gate(Gate::Rz(Angle::radians(-0.41)?), &[q], controls)?;
		builder.gate(Gate::Rx(Angle::radians(0.17)?), &[q], controls)?;
		wires.rotate_left(1);
	}
	let region = builder.finish()?.bind(&[])?;
	let outcome = region.clone().schedule_and_fuse(
		TerminalOptions::default(),
		&target,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	if outcome.report().status() != TerminalStatus::Complete
		|| (outcome.report().fusions() > 0) == pair
	{
		return Err(format!(
			"Unexpected Native V2 decision for pair={pair}, got {:?}",
			outcome.report()
		)
		.into());
	}
	let prepare = |region| -> Result<_, Box<dyn std::error::Error>> {
		let plan = Program::from_bound_region(region)?
			.verify()?
			.lower()?
			.plan()?;
		Ok(environment.prepare(plan)?)
	};
	let mut original = prepare(region)?;
	let mut selected = prepare(outcome.into_program())?;
	let inputs = RunInputs::default();
	let mut comparison = environment.state_vector(width)?;
	register.init_plus()?;
	comparison.init_plus()?;
	original.run(&mut register, &inputs)?;
	selected.run(&mut comparison, &inputs)?;
	for basis in 0..width.dimension() {
		#[expect(
			clippy::arithmetic_side_effects,
			reason = "Complex floating-point subtraction with a finite residual check"
		)]
		let difference = (register.amplitude(basis)? - comparison.amplitude(basis)?).norm();
		if !difference.is_finite() || difference > 1e-12 {
			return Err(
				format!("Amplitude {basis} differs by {difference} after selection").into(),
			);
		}
	}
	drop(comparison);

	let case = if pair { "two_controls" } else { "one_control" };
	for (variant, prepared) in [("original", &mut original), ("native_v2", &mut selected)] {
		let name = format!("runtime/cost_{case}_{variant}_6q");
		criterion.bench_function(&name, |b| {
			b.iter_custom(|iterations| {
				let mut elapsed = Duration::ZERO;
				for _ in 0..iterations {
					checked(register.init_plus());
					let started = Instant::now();
					let output = prepared.run(&mut register, &inputs);
					elapsed = elapsed.saturating_add(started.elapsed());
					black_box(checked(output));
				}
				elapsed
			});
		});
	}
	Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let environment = Environment::builder().build()?;
	let mut criterion = Criterion::default().configure_from_args();
	reuse::measure(&mut criterion, &environment)?;
	for pair in [false, true] {
		cost_execution(&mut criterion, &environment, pair)?;
	}
	let program = circuit! { qubit[10] q; h q[0]; cx q[0],q[9]; rz(0.17) q[4]; }?;
	let plan = program.verify()?.lower()?.plan()?;
	criterion.bench_function("runtime/preparation", |b| {
		b.iter_batched(
			|| plan.clone(),
			|plan| black_box(checked(environment.prepare(plan))),
			BatchSize::PerIteration,
		);
	});
	let mut prepared = environment.prepare(plan)?;
	let mut register = environment.state_vector(QubitCount::new(10)?)?;
	let inputs = RunInputs::default();
	criterion.bench_function("runtime/repeated_state_vector_execution", |b| {
		b.iter(|| {
			black_box(checked(prepared.run(&mut register, &inputs)));
		});
	});
	criterion.final_summary();
	drop(criterion);
	Ok(())
}
