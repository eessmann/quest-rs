//! Stage timings exclude cloning immutable inputs via per-iteration setup.
#[path = "compiler/beam.rs"]
mod beam;
#[path = "../tests/differential/reference.rs"]
mod reference;
#[path = "compiler/terminal.rs"]
mod terminal;

use criterion::{BatchSize, Criterion};
use quest_compile::{
	Angle, BoundGate, BudgetLedger, Constructed, Control, ControlState, CostProfile,
	DeploymentKind, DeploymentSnapshot, Gate, GateAction, LanguageError, Lowered, NativeWeights,
	NumericalPasses, OptimizationLimits, OptimizationTarget, Program, QuantumRegionBuilder,
	SimulatorProfile, Verified, circuit,
	dispatch_recipe::GateRecipe,
	language::{
		semantic::CompileLimits,
		vm::{GateRequest, Interpreter, QuantumBackend, RunInputs},
	},
};
use std::{fmt::Write as _, hint::black_box};

fn construct() -> Result<Program<Constructed>, LanguageError> {
	circuit! {
		qubit[4] q;
		int count = 4;
		for int i in [0:count] { h q[0]; cx q[0],q[1]; rz(0.3) q[2]; }
	}
}

/// Repeated calls to a shared leaf exercise the verifier without timing parsing.
fn shared_callees() -> Result<Program<Verified>, Box<dyn std::error::Error>> {
	let mut source = String::from("def leaf() {}\n");
	for i in 0..128 {
		writeln!(source, "def branch{i}() {{ leaf(); leaf(); }}")?;
	}
	for i in 0..128 {
		writeln!(source, "branch{i}();")?;
	}
	Ok(Program::parse(&source, "shared_callees")?.verify()?)
}

/// Observe every operand without including simulator kernels in the VM timing.
struct Observe;

impl QuantumBackend for Observe {
	type Error = std::convert::Infallible;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> Result<(), Self::Error> {
		black_box(request);
		Ok(())
	}
	fn measure(&mut self, _: usize) -> Result<bool, Self::Error> {
		Ok(false)
	}
	fn reset(&mut self, _: usize) -> Result<(), Self::Error> {
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> Result<(), Self::Error> {
		Ok(())
	}
}

fn replay(criterion: &mut Criterion) -> Result<(), Box<dyn std::error::Error>> {
	let program = Program::parse(
		"qubit[64] c; qubit[64] t; pow(4) @ negctrl @ rz(0.5) c, t;",
		"replay",
	)?
	.verify()?
	.lower()?
	.plan()?;
	if program.dispatch().gates().count() != 256 {
		return Err("expected 256 prepared dispatches".into());
	}
	let inputs = RunInputs::default();
	bench_stage(criterion, "compiler/replay_prepared_256", &(), |()| {
		Interpreter::default().run_prepared(
			program.ssa(),
			program.dispatch(),
			&mut Observe,
			&inputs,
			program.captures(),
		)
	})?;
	Ok(())
}

/// Compare the same sequence of native calls with and without retained recipes.
/// Every U has two negative controls. Exclude operand resolution and FFI.
fn recipes(criterion: &mut Criterion) -> quest_compile::Result<()> {
	let action = GateAction::Gate(BoundGate::U {
		theta: 0.4,
		phi: 0.2,
		lambda: 0.3,
	});
	let recipe = GateRecipe::lower(action.clone(), 2)?;
	let visit = |recipe: &GateRecipe| {
		for dispatch in recipe.dispatches() {
			black_box(dispatch);
		}
	};
	bench_stage(criterion, "compiler/recipe_prepared_u_256", &(), |()| {
		for _ in 0..256 {
			visit(black_box(&recipe));
		}
		quest_compile::Result::Ok(())
	})?;
	bench_stage(criterion, "compiler/recipe_dynamic_u_256", &(), |()| {
		for _ in 0..256 {
			visit(&GateRecipe::lower(
				black_box(&action).clone(),
				black_box(2),
			)?);
		}
		Ok(())
	})
}

/// Compare reporting work on 32 pairs of T and U, each U under both control signs.
/// Each forecast starts with a fresh work budget. Scoring reuses a completed forecast.
fn costs(criterion: &mut Criterion) -> quest_compile::Result<()> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let q = builder.qubit(0)?;
	let controls = [
		Control::new(builder.qubit(1)?, ControlState::Zero),
		Control::new(builder.qubit(2)?, ControlState::One),
	];
	let u = Gate::U {
		theta: Angle::radians(0.4)?,
		phi: Angle::radians(0.2)?,
		lambda: Angle::radians(0.3)?,
	};
	for _ in 0..32 {
		builder.gate(Gate::T, &[q], &[])?;
		builder.gate(u.clone(), &[q], &controls)?;
	}
	let region = builder.finish()?.bind(&[])?;
	bench_stage(criterion, "compiler/cost_logical_estimate_64", &(), |()| {
		black_box(&region).logical_estimate(SimulatorProfile::StateVector)
	})?;
	let plan = region.plan()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, false, false, 0, 1, 8)?;
	let native =
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?;
	let clifford = OptimizationTarget::once(deployment, CostProfile::CliffordTV2)?;
	let fresh_ledger = || BudgetLedger::new(OptimizationLimits::default());
	for (name, target) in [
		("compiler/cost_native_forecast_64", &native),
		("compiler/cost_clifford_t_forecast_64", &clifford),
	] {
		bench_stage(criterion, name, &(), |()| {
			target.forecast(black_box(&plan), &fresh_ledger())
		})?;
	}
	let forecast = native.forecast(&plan, &fresh_ledger())?;
	bench_stage(criterion, "compiler/cost_native_score_64", &(), |()| {
		native.native_score(black_box(&forecast))
	})
}

fn bench_stage<I: Clone, O, E>(
	criterion: &mut Criterion,
	name: &str,
	input: &I,
	mut run: impl FnMut(I) -> Result<O, E>,
) -> Result<(), E> {
	let mut failure = None;
	criterion.bench_function(name, |b| {
		b.iter_batched(
			|| input.clone(),
			|input| match run(input) {
				Ok(value) => Some(black_box(value)),
				Err(error) => {
					failure = Some(error);
					None
				}
			},
			BatchSize::PerIteration,
		);
	});
	failure.map_or(Ok(()), Err)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let mut criterion = Criterion::default().configure_from_args();
	replay(&mut criterion)?;
	recipes(&mut criterion)?;
	costs(&mut criterion)?;
	terminal::benchmarks(&mut criterion)?;
	beam::benchmarks(&mut criterion)?;
	bench_stage(
		&mut criterion,
		"compiler/construction_and_admission",
		&(),
		|()| construct(),
	)?;
	bench_stage(
		&mut criterion,
		"compiler/verify_shared_callees",
		shared_callees()?.ssa().program(),
		|program| program.verify(CompileLimits::default()),
	)?;
	let program = construct()?;
	bench_stage(
		&mut criterion,
		"compiler/verification_lowering_planning",
		&program,
		|program| {
			program
				.verify()
				.and_then(Program::<Verified>::lower)
				.and_then(Program::<Lowered>::plan)
		},
	)?;
	let verified = program.verify()?;
	bench_stage(
		&mut criterion,
		"compiler/classical_optimization",
		&verified,
		|program| {
			program.optimize_classical(quest_compile::classical::OptimizationLimits::default())
		},
	)?;
	bench_stage(
		&mut criterion,
		"compiler/exact_quantum_optimization",
		&verified,
		|program| program.optimize_quantum(quest_compile::StructuredQuantumOptions::default()),
	)?;
	criterion.final_summary();
	drop(criterion);
	Ok(())
}
