use super::Schedule;
use crate::{
	Complex64, Environment, Error, QubitCount,
	preparation::{NumericalStamp, RegisterShape, Requests},
};
use googletest::prelude::*;
use quest_compile::{
	FusionOptions, Gate, NumericalPasses, Operation, QuantumRegionBuilder, TargetOptimize,
};

#[gtest]
fn selected_finite_effects_return_bits_and_progress_on_warm_seeded_runs() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 2)?;
	let (a, target) = (b.qubit(0)?, b.qubit(1)?);
	let (coin, copy) = (b.bit(0)?, b.bit(1)?);
	let start = b.gate_if(coin, true, Gate::X, &[target], &[])?;
	b.gate(Gate::H, &[a], &[])?;
	b.gate(Gate::Z, &[a], &[])?;
	b.barrier(&[])?;
	let toss = b.measure(a, coin)?;
	b.depend(start, toss)?;
	b.gate_if(coin, true, Gate::X, &[target], &[])?;
	b.measure(target, copy)?;
	b.reset(a)?;
	b.gate_if(coin, false, Gate::X, &[target], &[])?;
	let region = b.finish()?.bind(&[])?;
	let env = Environment::builder().build()?;
	let count = QubitCount::new(2)?;
	let mut vector = env.state_vector(count)?;
	let mut wrong = env.density_matrix(count)?;
	let target = region
		.clone()
		.optimize_for(&vector.optimization_target()?)?;
	let selected = target.as_region_ref();
	let (fused, _) = region.fuse(FusionOptions::default())?;
	verify_true!(
		fused
			.instructions()
			.iter()
			.any(|i| matches!(i.operation(), Operation::Numerical { .. }))
	)?;
	let seeds = [9, 19];
	quest_sys::set_qu_est_seeds(&seeds)?;
	let expected = (0..32)
		.map(|_| -> Result<_> {
			vector.init_zero()?;
			vector.h(0)?;
			vector.z(0)?;
			let coin = vector.measure(0)?.as_bool();
			if coin {
				vector.x(1)?;
			}
			let _copy = vector.measure(1)?;
			let _reset = vector.measure(0)?;
			Ok(coin)
		})
		.collect::<Result<Vec<_>>>()?;
	verify_true!(expected.contains(&true) && expected.contains(&false))?;
	for (instructions, bits, provenance, deployment) in [
		(
			fused.instructions(),
			fused.num_bits(),
			fused.provenance(),
			None,
		),
		(
			selected.instructions,
			selected.num_bits,
			selected.provenance,
			Some(selected.deployment),
		),
	] {
		let inputs = env.resources.preparation_inputs()?;
		let mut requests = Requests::new(&inputs, 2)?;
		requests.fixed(provenance.retained_bytes()?)?;
		let mut schedule = Schedule::request(&mut requests, instructions, bits)?;
		let active = requests.admit()?;
		let (hold, uploads) = active.reserve(&env.resources)?;
		let stamp = NumericalStamp::new(&env.resources, 2, &active, &inputs, deployment);
		let mut pools = active.materialize()?;
		drop(uploads);
		if deployment.is_some() {
			wrong.init_zero()?;
			verify_true!(matches!(
				stamp.admit_run(RegisterShape::of(&wrong), &inputs.fingerprint),
				Err(Error::DeploymentMismatch { .. })
			))?;
			verify_eq!(wrong.entry(0, 0)?, Complex64::ONE)?;
		}
		quest_sys::set_qu_est_seeds(&seeds)?;
		for &coin in &expected {
			vector.init_zero()?;
			let shape = RegisterShape::of(&vector);
			let token = stamp.admit_run(shape, &env.resources.fingerprint()?)?;
			stamp.verify_token(&token, shape)?;
			let output = vector.run_admitted(|state| schedule.execute(state, &mut pools))?;
			verify_eq!(output.bits, &[coin, coin])?;
			verify_eq!(output.completed_measurements, 2)?;
			verify_eq!(output.completed_resets, 1)?;
			// H followed by Z gives a negative amplitude on the one branch.
			// Allow four binary64 ulps for fusion and normalization after measurement.
			let sign = if coin { -1.0 } else { 1.0 };
			verify_that!(vector.amplitude(2)?.re, near(sign, 4. * f64::EPSILON))?;
			verify_eq!(vector.amplitude(2)?.im, 0.)?;
		}
		drop((pools, schedule, hold));
	}
	Ok(())
}

#[gtest]
fn one_guard_covers_finite_effects_and_limited_uses_of_the_same_matrix() -> Result<()> {
	use crate::{
		error::StructuredExecutionError,
		execution::profiles::{
			finite::FiniteOperations,
			tests::{complex_flip, matrix_routine},
		},
	};
	use quest_compile::language::{
		SourceMap,
		routine::inspect,
		vm::{InterpreterLimits, RuntimeCause, direct::prepared::Progress},
	};
	let env = Environment::builder().build()?;
	let mut vector = env.state_vector(QubitCount::new(2)?)?;
	let mut b = QuantumRegionBuilder::new(2, 1)?;
	let (flag, data) = (b.qubit(0)?, b.qubit(1)?);
	let matrix = complex_flip()?;
	b.numerical(matrix.clone(), &[data], &[])?;
	b.gate(Gate::X, &[flag], &[])?;
	b.measure(flag, b.bit(0)?)?;
	b.reset(flag)?;
	let caller = b.finish()?;
	let plan = caller.clone().bind(&[])?;
	let call = inspect::bind(
		&caller,
		matrix_routine(matrix)?.adjoint().repeat(2)?,
		&[data],
		&[],
		&[],
		&[],
	)?;
	let inputs = env.resources.preparation_inputs()?;
	let prepare = |first| -> Result<_> {
		let mut requests = Requests::new(&inputs, plan.num_qubits())?;
		requests.fixed(plan.provenance().retained_bytes()?)?;
		let schedule = |requests: &mut Requests<'_>| {
			Schedule::request(requests, plan.instructions(), plan.num_bits())
		};
		let calls =
			|requests: &mut Requests<'_>| FiniteOperations::request(requests, &[&call], |_, _| {});
		let (native, sites) = if first {
			(schedule(&mut requests)?, calls(&mut requests)?)
		} else {
			let sites = calls(&mut requests)?;
			(schedule(&mut requests)?, sites)
		};
		Ok((native, sites, requests.admit()?))
	};
	let (mut native, mut calls, active) = prepare(true)?;
	let report = active.preparation_report();
	verify_eq!((report.matrix_variants, report.matrix_pairs), (1, 1))?;
	verify_eq!(report, prepare(false)?.2.preparation_report())?;
	let (hold, uploads) = active.reserve(&env.resources)?;
	let stamp = NumericalStamp::new(&env.resources, 2, &active, &inputs, None);
	let mut pools = active.materialize()?;
	drop(uploads);
	let site = calls.sites().next().or_fail()?;
	// Two body operations plus the binding and invocation charges.
	// This is the invocation's own budget, separate from target debits.
	for steps in [4, 3, 4] {
		vector.init_zero()?;
		let shape = RegisterShape::of(&vector);
		let token = stamp.admit_run(shape, &env.resources.fingerprint()?)?;
		stamp.verify_token(&token, shape)?;
		let result = vector.run_admitted(|state| {
			let done = native.execute(state, &mut pools)?;
			let progress = Progress {
				context: &[],
				span: None,
				instruction: plan.instructions().len(),
				steps: 0,
				completed_measurements: done.completed_measurements,
				completed_resets: done.completed_resets,
			};
			let limits = InterpreterLimits {
				steps,
				..InterpreterLimits::default()
			};
			calls
				.run(site, progress, limits, state, &pools)
				.map_err(|e| {
					let diagnostic = e.diagnostic(&SourceMap::default());
					Error::StructuredExecution(Box::new(StructuredExecutionError::new(
						e, diagnostic,
					)))
				})
		});
		if steps == 4 {
			verify_eq!(result?, 4)?;
			// M† M† M |0> = -i |1>.
			verify_eq!(vector.amplitude(2)?, -Complex64::I)?;
		} else {
			let Err(Error::StructuredExecution(error)) = result else {
				return fail!("expected invocation limit refusal");
			};
			verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
			verify_eq!(error.instruction, Some(plan.instructions().len()))?;
			verify_eq!(
				(error.completed_measurements, error.completed_resets),
				(1, 1)
			)?;
			verify_true!(matches!(
				vector.amplitude(0),
				Err(Error::IndeterminateRegister)
			))?;
		}
	}
	drop((pools, native, calls, hold));
	Ok(())
}
