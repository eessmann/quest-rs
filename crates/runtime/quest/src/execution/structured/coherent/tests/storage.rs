use super::Standalone;
use super::{Complex64 as C, Environment, InterpreterLimits, QubitCount, invoke, prepare_dispatch};
use crate::{
	Error, MemoryBudget,
	execution::profiles::tests::{complex_flip, matrix_routine},
};
use googletest::prelude::*;
use quest_compile::language::vm::RuntimeCause;
use std::time::Instant;

#[gtest]
fn fixed_repetitions_share_admission_space_and_exact_budget_retries() -> Result<()> {
	compare_repetitions(false)
}

#[gtest]
#[ignore = "explicit timing of two million native operations"]
fn measure_cold_and_warm_million_call_effects() -> Result<()> {
	compare_repetitions(true)
}

fn exact_budget<'env>(
	env: &'env Environment,
	report: crate::PreparationReport,
	prepare: impl Fn() -> crate::Result<super::super::Pending<'env>>,
) -> Result<usize> {
	let resources = &env.resources;
	let live = env.allocated_bytes();
	let available = resources.preparation_inputs()?.available;
	let attempt = |budget| -> Result<bool> {
		let hold = resources.reserve(available.checked_sub(budget).or_fail()?)?;
		let success = match prepare() {
			Ok(plan) => {
				verify_eq!(plan.materialize()?.preparation_report(), report)?;
				true
			}
			Err(Error::Budget { .. } | Error::Circuit(quest_compile::Error::StorageLimit)) => false,
			Err(Error::StructuredExecution(err))
				if matches!(err.cause, RuntimeCause::StorageLimit) =>
			{
				false
			}
			Err(error) => return Err(error.into()),
		};
		drop(hold);
		verify_eq!(env.allocated_bytes(), live)?;
		Ok(success)
	};
	let (mut low, mut high) = (0usize, available);
	while low < high {
		let budget = low.midpoint(high);
		if attempt(budget)? {
			high = budget;
		} else {
			low = budget.checked_add(1).or_fail()?;
		}
	}
	verify_true!(attempt(high)?)?;
	verify_false!(attempt(high.checked_sub(1).or_fail()?)?)?;
	verify_true!(attempt(high)?)?;
	Ok(high)
}

fn repeated_matrix(
	base: &quest_compile::Routine<quest_compile::Numerical>,
	count: usize,
) -> Result<quest_compile::__macro_support::Invocation> {
	let child = base.repeat(count)?;
	Ok(invoke! {
		routine child[1] = ${child};
		array[int,2] data = {6,7};
		data[1] *= data[0];
		qubit[2] q;
		adjoint @ negctrl @ child q[0], q[1];
		output array[int,2] answer = data;
	}?)
}

fn compare_repetitions(long_run: bool) -> Result<()> {
	let env = Environment::builder()
		.memory_budget(MemoryBudget::new(4 << 20))
		.build()?;
	let resources = &env.resources;
	let mut vector = env.state_vector(QubitCount::new(2)?)?;
	let before = env.allocated_bytes();
	let deployment = vector.deployment().compiler_snapshot()?;
	let base = matrix_routine(complex_flip()?)?.adjoint();
	let mut measure = |count: usize| -> Result<_> {
		let source = repeated_matrix(&base, count)?;
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let prepare = || {
			let inputs = resources.preparation_inputs()?;
			resources.close_coherent(
				source.clone(),
				&dispatch,
				&inputs,
				Standalone(deployment),
				None,
				|_| Ok(()),
			)
		};
		let mut result = None;
		let start = Instant::now();
		let setup = allocation_counter::measure(|| result = Some(prepare()));
		let elapsed = start.elapsed();
		let admitted = result.or_fail()??;
		let report = admitted.preparation_report();
		let steps = admitted.output().steps;
		verify_eq!(steps.checked_sub(count), Some(23))?;
		verify_eq!((report.matrix_pairs, report.matrix_variants), (1, 1))?;
		let mut owner = admitted.materialize()?;
		verify_eq!(owner.prepared_routine_profiles(), 2)?;
		let live = env.allocated_bytes();
		verify_eq!(live.checked_sub(before), Some(report.retained_bytes))?;
		let available = resources.preparation_inputs()?.available;
		let high = exact_budget(&env, report, prepare)?;
		eprintln!(
			"uses {count}, steps {steps}, admission {elapsed:?}, peak {high}, {report:?}, {setup:?}"
		);
		let copy = dispatch.output_storage().or_fail()?;
		let reserve = |allowed| resources.reserve(available.saturating_sub(allowed));
		vector.init_zero()?;
		let short = reserve(copy.checked_sub(1).or_fail()?)?;
		verify_true!(matches!(
			owner.admit_run(&mut vector),
			Err(Error::Budget { .. })
		))?;
		drop(short);
		verify_eq!(vector.amplitude(0)?, C::ONE)?;
		for warm in [false, true]
			.into_iter()
			.filter(|_| count < 1_000_000 || long_run)
		{
			vector.init_zero()?;
			let exact = reserve(copy)?;
			let run = owner.admit_run(&mut vector)?;
			let mut outcome = None;
			let start = Instant::now();
			let effect = allocation_counter::measure(|| outcome = Some(run.execute()));
			let elapsed = start.elapsed();
			let mut output = outcome.or_fail()??;
			drop(exact);
			verify_eq!(env.allocated_bytes(), live)?;
			verify_eq!(output.steps, steps)?;
			verify_eq!(
				output.outputs["answer"].as_array().or_fail()?[1]
					.as_scalar()
					.or_fail()?
					.to_i128()?,
				42
			)?;
			output.outputs.clear();
			eprintln!("uses {count}, warm {warm}, {elapsed:?}, {effect:?}");
			verify_eq!(effect.count_total, 0)?;
			// The two adjoints cancel. M|0> = |1> and M^4 = -I.
			verify_eq!(
				vector.amplitude(0)?,
				C::from(f64::from(count.is_multiple_of(8)))
			)?;
			verify_eq!(vector.amplitude(2)?, C::from(f64::from(count % 8 == 1)))?;
		}
		drop(owner);
		verify_eq!(env.allocated_bytes(), before)?;
		Ok((
			high,
			report,
			setup.count_total,
			setup.bytes_total,
			setup.bytes_max,
		))
	};
	let one = measure(1)?;
	verify_eq!(one, measure(65)?)?;
	verify_eq!(one, measure(1_000_000)?)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "bounded analytic phase on a three-qubit state"
)]
fn precharged_affine_temporaries_return_to_zero_for_each_binding() -> Result<()> {
	use quest_compile::{
		Angle, Gate, QuantumRegionBuilder, Routine, Unitary, language::semantic::CompileLimits,
	};
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(region.parameter("theta")?)?;
	let angle = theta
		.scaled_ratio(2.into(), 3.into())?
		.added(&Angle::pi(1, 7)?)?;
	region.gate(Gate::Rz(angle.clone()), &[region.qubit(0)?], &[])?;
	region.global_phase(angle, &[])?;
	let limits = CompileLimits::default();
	let leaf = Routine::<Unitary>::from_region(&region.finish()?, limits)?;
	// An adjoint forces the same forwarding definition for a single use.
	let body = leaf.adjoint().select(&leaf, limits)?.adjoint();
	let env = Environment::builder().build()?;
	let mut vector = env.state_vector(QubitCount::new(3)?)?;
	let mut run = |count| -> Result<_> {
		let step = body.repeat(count)?;
		let source = invoke! {
			routine step(theta)[2] = ${step};
			qubit[3] q;
			negctrl @ step(3.0) q[1],q[2],q[0];
			adjoint @ negctrl @ step(-0.0) q[1],q[2],q[0];
		}?;
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		use super::super::AdmissionEvent;
		let mut angles = vec![];
		let mut phases = vec![];
		let plan = env.resources.close_coherent(
			source,
			&dispatch,
			&env.resources.preparation_inputs()?,
			Standalone(vector.deployment().compiler_snapshot()?),
			None,
			|event| {
				match event {
					AdmissionEvent::Phase(value) => phases.push(value.to_bits()),
					AdmissionEvent::GateAngle(value) => angles.push(value.to_bits()),
					_ => {}
				}
				Ok(())
			},
		)?;
		// Both select arms bind the same leaf in each direction. Each
		// new actual must be checked even though the profile is shared.
		verify_eq!(phases, angles)?;
		let [first, second, third, fourth]: [u64; 4] = phases.try_into().ok().or_fail()?;
		verify_eq!(first, second)?;
		verify_eq!(third, fourth)?;
		verify_ne!(first, third)?;
		let mut owner = plan.materialize()?;
		let report = owner.preparation_report();
		let mut peak = 0;
		for column in 0..8 {
			let mut initial = [C::ZERO; 8];
			initial[column] = C::ONE;
			vector.init_pure(&initial)?;
			let run = owner.admit_run(&mut vector)?;
			let mut result = None;
			let usage = allocation_counter::measure(|| result = Some(run.execute()));
			result.or_fail()??;
			verify_gt!(usage.count_total, 0)?;
			verify_eq!(usage.bytes_current, 0)?;
			verify_le!(usize::try_from(usage.bytes_max)?, report.retained_bytes)?;
			peak = peak.max(usage.bytes_max);
			if column < 2 {
				eprintln!("affine calls {count}, column {column}, {report:?}, {usage:?}");
			}
			// Difference of affine angles is 2. Selector 1 negates both.
			// The global phase shifts the Rz eigenphases to 1 and 3.
			let phase = if column & 2 != 0 {
				0.
			} else if column & 4 == 0 {
				1.
			} else {
				3.
			};
			let direction = if column & 1 == 0 { 1. } else { -1. };
			let n = f64::from(u32::try_from(count)?);
			let expected = C::cis(direction * n * phase);
			for row in 0..8 {
				let value = if row == column { expected } else { C::ZERO };
				// Four binary64 complex products per iteration and four ulps each.
				verify_that!(
					(vector.amplitude(row)? - value).norm(),
					le(16. * f64::EPSILON * n)
				)?;
			}
		}
		Ok((report, peak))
	};
	verify_eq!(run(1)?, run(64)?)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "two rotations through pi/8 on a single qubit"
)]
fn shared_exact_captures_charge_one_allocation_and_preserve_both_rotations() -> Result<()> {
	use quest_compile::Angle;
	let make_angle = || -> Result<_> {
		let mut angle = Angle::pi(1, 4096)?;
		for _ in 0..9 {
			angle = angle.added(&angle)?;
		}
		Ok(angle)
	};
	let env = Environment::builder()
		.memory_budget(MemoryBudget::new(16 << 20))
		.build()?;
	let resources = &env.resources;
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	let before = env.allocated_bytes();
	let deployment = state.deployment().compiler_snapshot()?;
	let first = make_angle()?;
	let bytes = first.retained_bytes()?;
	let mut measure = |second: Angle| -> Result<_> {
		let source = invoke! {
			qubit q;
			rz(${first.clone()}) q;
			rz(${second}) q;
		}?;
		verify_eq!(source.verified().captures().exact.len(), 2)?;
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let prepare = || {
			let inputs = resources.preparation_inputs()?;
			resources.close_coherent(
				source.clone(),
				&dispatch,
				&inputs,
				Standalone(deployment),
				None,
				|_| Ok(()),
			)
		};
		let mut owner = prepare()?.materialize()?;
		let report = owner.preparation_report();
		let high = exact_budget(&env, report, prepare)?;
		eprintln!("shared angle comparison, peak {high}, {report:?}");
		for (column, phase) in [
			(0, -std::f64::consts::FRAC_PI_8),
			(1, std::f64::consts::FRAC_PI_8),
		] {
			let mut input = [C::ZERO; 2];
			input[column] = C::ONE;
			state.init_pure(&input)?;
			owner.admit_run(&mut state)?.execute()?;
			// Each Rz contributes half its angle to the basis phase.
			// Allow four binary64 ulps per complex multiplication.
			verify_that!(
				(state.amplitude(column)? - C::cis(phase)).norm(),
				le(8. * f64::EPSILON)
			)?;
			verify_eq!(state.amplitude(column ^ 1)?, C::ZERO)?;
		}
		drop(owner);
		verify_eq!(env.allocated_bytes(), before)?;
		let open = env.prepare_checked(source, &dispatch, None)?;
		Ok((
			report.retained_bytes,
			open.preparation_report().retained_bytes,
		))
	};
	let shared = measure(first.clone())?;
	let separate = measure(make_angle()?)?;
	verify_eq!(separate.0.checked_sub(shared.0), Some(bytes))?;
	verify_eq!(separate.1.checked_sub(shared.1), Some(bytes))?;
	verify_eq!(env.allocated_bytes(), before)
}
