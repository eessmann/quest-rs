use crate::{Complex64, Environment, QubitCount};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::invoke,
	Angle, Gate, QuantumRegionBuilder, Routine, Unitary,
	language::{
		semantic::CompileLimits,
		vm::{InterpreterLimits, RunInputs, direct::prepared::prepare_dispatch},
	},
};

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "bounded rotation amplitudes"
)]
fn prepared_calls_rebind_wires_angles_and_phase_on_warm_runs() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(b.parameter("theta")?)?;
	b.gate(Gate::Ry(theta), &[b.qubit(0)?], &[])?;
	b.global_phase(Angle::pi(1, 4)?, &[])?;
	let step = Routine::<Unitary>::from_region(&b.finish()?, CompileLimits::default())?;
	let invocation = invoke! {
		routine step(theta)[1] = ${step};
		qubit[3] q;
		h q[0];
		pow(2) @ negctrl @ step(0.5) q[0], q[1];
		adjoint @ negctrl @ step(0.25) q[0], q[2];
	}?;
	let entry = invocation.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
	let env = Environment::builder().build()?;
	let mut library = crate::preparation::GateRecipeLibrary::default();
	let mut owner = env.prepare_checked(invocation, &dispatch, Some(&mut library))?;
	drop(library);
	verify_eq!(owner.prepared_routine_profiles(), 1)?;
	verify_eq!(owner.prepared_static_gates(), 1)?;
	let report = owner.preparation_report();
	let mut state = env.state_vector(QubitCount::new(3)?)?;
	for _ in 0..2 {
		state.init_zero()?;
		let result = owner.run(&mut state, &RunInputs::default())?;
		verify_eq!(result.allocated_qubits, 3)?;
		// H splits the two control sectors. The negative branch gets
		// Ry(1) and Ry(-1/4) and one remaining quarter-pi phase.
		let scale = std::f64::consts::FRAC_1_SQRT_2;
		for i in 0..8 {
			let expected = if i & 1 == 1 {
				Complex64::from(if i == 1 { scale } else { 0.0 })
			} else {
				let a = if i & 2 == 0 {
					0.5f64.cos()
				} else {
					0.5f64.sin()
				};
				let b = if i & 4 == 0 {
					0.125f64.cos()
				} else {
					-0.125f64.sin()
				};
				Complex64::new(0.5, 0.5) * (a * b)
			};
			// Fewer than ten binary64 gate actions including sin/cos and phases.
			verify_that!((state.amplitude(i)? - expected).norm(), le(1e-13))?;
		}
	}
	verify_eq!(owner.preparation_report(), report)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "three-qubit basis permutation and outer products"
)]
fn mixed_signs_and_adjoint_preserve_all_columns_and_density_coherences() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	use Complex64 as C;
	use quest_compile::MatrixPolicy;
	let env = Environment::builder().build()?;
	let mut vector = env.state_vector(QubitCount::new(3)?)?;
	let mut density = env.density_matrix(QubitCount::new(3)?)?;
	for explicit in [false, true] {
		let matrix = complex_flip()?;
		let flip = matrix_routine(if explicit {
			matrix.admit_unitary(0., MatrixPolicy::default(), 64)?
		} else {
			matrix
		})?;
		let invocation = invoke! {
			routine flip[1] = ${flip};
			qubit[3] q;
			negctrl @ ctrl @ flip q[0],q[1],q[2];
			adjoint @ ctrl @ negctrl @ flip q[0],q[1],q[2];
			pow(0) @ flip q[0];
		}?;
		let dispatch = prepare_dispatch(
			invocation.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let mut owner = env.prepare_checked(invocation, &dispatch, None)?;
		verify_eq!(owner.prepared_routine_profiles(), 2)?;
		verify_eq!(owner.prepared_matrix_variants(), 2)?;
		verify_eq!(owner.prepared_matrix_pairs(), if explicit { 1 } else { 2 })?;
		let args = RunInputs::default();
		for column in 0..8 {
			let mut input = [C::ZERO; 8];
			input[column] = C::ONE;
			vector.init_pure(&input)?;
			owner.run(&mut vector, &args)?;
			// M|0> = |1>, M|1> = i|0>. The adjoint acts on 01 (q1:q0).
			let (dest, phase) = match column {
				1 => (5, -C::I),
				5 => (1, C::ONE),
				2 => (6, C::ONE),
				6 => (2, C::I),
				_ => (column, C::ONE),
			};
			for row in 0..8 {
				verify_eq!(
					vector.amplitude(row)?,
					if row == dest { phase } else { C::ZERO }
				)?;
			}
			if column != 0 {
				// Mix each column with the untouched zero sector to reveal its phase.
				let s = C::from(std::f64::consts::FRAC_1_SQRT_2);
				input[0] = s;
				input[column] = C::I * s;
				density.init_pure(&input)?;
				owner.run(&mut density, &args)?;
				let mut expected = [C::ZERO; 8];
				expected[0] = s;
				expected[dest] = C::I * s * phase;
				for (row, a) in expected.iter().enumerate() {
					for (col, b) in expected.iter().enumerate() {
						// One initialization and two monomial products in binary64.
						verify_that!(
							(density.entry(row, col)? - *a * b.conj()).norm(),
							le(8. * f64::EPSILON)
						)?;
					}
				}
			}
		}
	}
	Ok(())
}

#[gtest]
fn exact_preparation_budget_rejects_one_byte_less_and_keeps_a_live_owner() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	use crate::{Error, MemoryBudget};
	let flip = matrix_routine(complex_flip()?)?;
	let source = invoke! {
		routine flip[1] = ${flip};
		qubit q;
		flip q;
	}?;
	let entry = source.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
	let env = Environment::builder()
		.memory_budget(MemoryBudget::new(4 << 20))
		.build()?;
	let prepare = || env.prepare_checked(source.clone(), &dispatch, None);
	let mut survivor = prepare()?;
	let mut vector = env.state_vector(QubitCount::new(1)?)?;
	let before = env.allocated_bytes();
	let available = env.memory_budget().bytes().checked_sub(before).or_fail()?;
	let attempt = |budget: usize| -> Result<bool> {
		let hold = env
			.resources
			.reserve(available.checked_sub(budget).or_fail()?)?;
		let admitted = match prepare() {
			Ok(owner) => {
				verify_eq!(owner.preparation_report(), survivor.preparation_report())?;
				true
			}
			Err(Error::Budget { .. } | Error::Circuit(quest_compile::Error::StorageLimit)) => false,
			Err(e) => return Err(e.into()),
		};
		drop(hold);
		verify_eq!(env.allocated_bytes(), before)?;
		Ok(admitted)
	};
	verify_false!(attempt(0)?)?;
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
	println!(
		"preparation peak {high}, retained {}",
		survivor.preparation_report().retained_bytes
	);
	vector.init_zero()?;
	survivor.run(&mut vector, &RunInputs::default())?;
	verify_eq!(vector.amplitude(1)?, Complex64::ONE)?;
	drop((survivor, vector));
	verify_eq!(env.allocated_bytes(), 0)
}

fn prepare(
	env: &Environment,
	source: quest_compile::__macro_support::Invocation,
) -> Result<super::PreparedProgram<'_>> {
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	Ok(env.prepare_checked(source, &dispatch, None)?)
}

fn input(value: bool) -> Result<RunInputs> {
	use quest_compile::language::classical::ScalarValue;
	let mut args = RunInputs::default();
	args.insert(
		"change",
		crate::ClassicalValue::Scalar(ScalarValue::boolean(value)),
	)?;
	Ok(args)
}

fn next_coins(env: &Environment) -> Result<Vec<bool>> {
	let mut direct = env.state_vector(QubitCount::new(1)?)?;
	(0..32)
		.map(|_| {
			direct.init_zero()?;
			direct.h(0)?;
			Ok(direct.measure(0)?.as_bool())
		})
		.collect()
}

#[gtest]
fn input_and_stamp_rejections_precede_limits_storage_and_seeding() -> Result<()> {
	use crate::{Error, Shots};
	use quest_compile::language::{
		classical::{ScalarValue, Width},
		vm::RuntimeCause,
	};
	let env = Environment::builder().build()?;
	let mut owner = prepare(
		&env,
		invoke! {
			qubit q;
			x q;
			output bit outcome = measure q;
			input bool change;
			output bool echo = change;
		}?,
	)?;
	let width = QubitCount::new(1)?;
	let mut vector = env.state_vector(width)?;
	let mut other = env.state_vector(QubitCount::new(2)?)?;
	let initial = [Complex64::new(0.5, 0.5), Complex64::new(-0.5, 0.5)];
	vector.init_pure(&initial)?;
	other.init_zero()?;
	let shots = Shots::new(8)?;
	let empty = RunInputs::default();
	let mut wrong = RunInputs::default();
	wrong.insert(
		"change",
		crate::ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 1)?),
	)?;
	let mut extra = input(false)?;
	extra.insert(
		"unexpected",
		crate::ClassicalValue::Scalar(ScalarValue::boolean(false)),
	)?;
	let args = input(true)?;
	quest_sys::set_qu_est_seeds(&[31, 47])?;
	let seeds = quest_sys::get_qu_est_seeds()?;
	let prefix = next_coins(&env)?;
	let held = env.allocated_bytes();
	let no_room = env.memory_budget().bytes().checked_sub(held).or_fail()?;
	{
		let _held = env.resources.reserve(no_room)?;
		for (i, invalid) in [&empty, &wrong, &extra].into_iter().enumerate() {
			let Err(Error::StructuredExecution(error)) = owner.sample_zeroed(shots, &[99], invalid)
			else {
				return fail!("bad input must reject before allocating");
			};
			verify_true!(matches!(
				(i, &error.cause),
				(0, RuntimeCause::MissingInput(_))
					| (1, RuntimeCause::InputType(_))
					| (2, RuntimeCause::UnexpectedInput(_))
			))?;
			let Err(Error::StructuredExecution(run_error)) = owner.run_with_limits(
				&mut vector,
				invalid,
				InterpreterLimits {
					steps: 0,
					..InterpreterLimits::default()
				},
			) else {
				return fail!("bad input must precede the step limit");
			};
			verify_eq!(run_error.diagnostic(), error.diagnostic())?;
		}
		verify_true!(matches!(
			owner.sample_zeroed(shots, &[99], &args),
			Err(Error::Budget { .. })
		))?;
	}
	for invalid in [&[][..], &[7; 17]] {
		verify_true!(matches!(
			owner.sample_zeroed(shots, invalid, &args),
			Err(Error::Value(_))
		))?;
	}
	verify_true!(matches!(
		owner.run(&mut other, &args),
		Err(Error::RegisterMismatch)
	))?;
	verify_eq!(other.amplitude(0)?, Complex64::ONE)?;
	let epsilon = quest_sys::get_qu_est_validation_epsilon()?;
	quest_sys::set_qu_est_validation_epsilon(epsilon + epsilon)?;
	let run = owner.run(&mut vector, &args);
	let batch = owner.sample_zeroed(shots, &[99], &args);
	quest_sys::set_qu_est_validation_epsilon(epsilon)?;
	verify_true!(matches!(run, Err(Error::ConfigurationChanged)))?;
	verify_true!(matches!(batch, Err(Error::ConfigurationChanged)))?;
	verify_eq!(env.allocated_bytes(), held)?;
	verify_eq!(quest_sys::get_qu_est_seeds()?, seeds)?;
	verify_eq!(vector.amplitudes(0, 2)?, initial)?;
	let continuation = next_coins(&env)?;
	quest_sys::set_qu_est_seeds(&[31, 47])?;
	verify_eq!(next_coins(&env)?, prefix)?;
	verify_eq!(next_coins(&env)?, continuation)?;
	for change in [true, false, true] {
		vector.init_zero()?;
		let args = input(change)?;
		let output = owner.run(&mut vector, &args)?;
		verify_eq!(output.outputs.get("echo"), args.get("change"))?;
	}
	Ok(())
}

#[gtest]
fn batches_seed_once_and_restore_zero_for_every_shot() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let env = Environment::builder().build()?;
	let source = invoke! {
		qubit q;
		output bit start = measure q;
		h q;
		output bit coin = measure q;
		if (!bool(coin)) { x q; }
	}?;
	let check = |seeds: &[u32], shots| -> Result<()> {
		let mut owner = prepare(&env, source.clone())?;
		let result =
			owner.sample_zeroed(crate::Shots::new(shots)?, seeds, &RunInputs::default())?;
		let mut direct = env.state_vector(QubitCount::new(1)?)?;
		verify_eq!(result.seeds.as_slice(), seeds)?;
		verify_eq!(result.runs.len(), shots)?;
		quest_sys::set_qu_est_seeds(seeds)?;
		for output in result.runs {
			direct.init_zero()?;
			verify_false!(direct.measure(0)?.as_bool())?;
			direct.h(0)?;
			let coin = direct.measure(0)?.as_bool();
			let bit = |name: &str| -> Result<u64> {
				Ok(output
					.outputs
					.get(name)
					.or_fail()?
					.as_scalar()
					.or_fail()?
					.raw_bits()?)
			};
			verify_eq!(bit("start")?, 0)?;
			verify_eq!(bit("coin")?, u64::from(coin))?;
			verify_eq!(output.completed_measurements, 2)?;
			verify_eq!(output.completed_resets, 0)?;
		}
		Ok(())
	};
	check(&[19], 32)?;
	check(&[17; 16], 32)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(
			proptest::collection::vec(proptest::prelude::any::<u32>(), 1..=16),
			2usize..=12,
		),
		|(seeds, shots)| check(&seeds, shots).map_err(|e| TestCaseError::fail(e.to_string())),
	)?;
	Ok(())
}

#[gtest]
fn failed_reverse_call_preserves_feedback_progress_and_next_samples() -> Result<()> {
	use crate::Error::{IndeterminateRegister, StructuredExecution};
	use quest_compile::language::{
		classical::{FloatWidth, ScalarValue, ValueError},
		vm::RuntimeCause,
	};
	let env = Environment::builder().build()?;
	let mut owner = prepare(
		&env,
		invoke! {
			gate inner(theta) a { h a; rz(pi / theta) a; }
			gate outer(theta) a { x a; inner(1.0) a; inner(theta) a; }
			input float theta;
			qubit[2] q;
			h q[0];
			output bit coin = measure q[0];
			if (bool(coin)) { x q[1]; }
			reset q[0];
			adjoint @ outer(theta) q[1];
			output bit later = measure q[1];
		}?,
	)?;
	let args = |theta| -> Result<RunInputs> {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"theta",
			crate::ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
		)?;
		Ok(inputs)
	};
	let good = args(1.0)?;
	let bad = args(0.0)?;
	let width = QubitCount::new(2)?;
	let mut vector = env.state_vector(width)?;
	let mut density = env.density_matrix(width)?;
	let check = |result: crate::Result<_>| -> Result<()> {
		let Err(StructuredExecution(error)) = result else {
			return fail!("expected a binding failure");
		};
		verify_true!(matches!(
			error.cause,
			RuntimeCause::Value(ValueError::DivisionByZero)
		))?;
		verify_eq!(
			(error.completed_measurements, error.completed_resets),
			(1, 1)
		)?;
		verify_eq!(error.context.len(), 3)?;
		let diagnostic = error.diagnostic();
		verify_eq!(diagnostic.provenance.execution.len(), 3)?;
		verify_true!(diagnostic.labels.is_empty())?;
		verify_true!(diagnostic.occurrence.is_some())?;
		let location = format!("Rust source location: {}:", file!());
		verify_true!(diagnostic.notes.iter().any(|n| n.starts_with(&location)))?;
		Ok(())
	};
	density.init_zero()?;
	check(owner.run(&mut density, &bad))?;
	verify_true!(matches!(density.entry(0, 0), Err(IndeterminateRegister)))?;
	verify_true!(matches!(
		owner.run(&mut density, &good),
		Err(IndeterminateRegister)
	))?;
	density.init_zero()?;
	verify_eq!(owner.run(&mut density, &good)?.completed_measurements, 2)?;
	let seeds = [7, 11, 13];
	quest_sys::set_qu_est_seeds(&seeds)?;
	vector.init_zero()?;
	check(owner.run(&mut vector, &bad))?;
	verify_true!(matches!(vector.amplitude(0), Err(IndeterminateRegister)))?;
	verify_true!(matches!(
		owner.run(&mut vector, &good),
		Err(IndeterminateRegister)
	))?;
	let after = next_coins(&env)?;
	// The only RNG consumers before failure are the coin and vector reset.
	quest_sys::set_qu_est_seeds(&seeds)?;
	vector.init_zero()?;
	vector.h(0)?;
	let _coin = vector.measure(0)?;
	let _reset = vector.measure(0)?;
	verify_eq!(next_coins(&env)?, after)?;
	vector.init_zero()?;
	verify_eq!(owner.run(&mut vector, &good)?.completed_measurements, 2)
}

#[gtest]
fn one_and_a_million_adjoint_uses_keep_the_same_native_and_run_storage() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	use std::time::Instant;
	let env = Environment::builder().build()?;
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	// An adjoint requires the same forwarding definition even for one use.
	let base = matrix_routine(complex_flip()?)?.adjoint();
	let mut measure = |n: usize| -> Result<_> {
		let handle = base.repeat(n)?;
		let source = invoke! {
			routine step[1] = ${handle};
			qubit q;
			step q;
		}?;
		let mut prepared = None;
		let start = Instant::now();
		let setup = allocation_counter::measure(|| prepared = Some(prepare(&env, source)));
		let elapsed = start.elapsed();
		let mut owner = prepared.or_fail()??;
		let report = owner.preparation_report();
		verify_eq!(owner.prepared_routine_profiles(), 2)?;
		verify_eq!(
			(
				owner.prepared_matrix_variants(),
				owner.prepared_matrix_pairs()
			),
			(1, 1)
		)?;
		eprintln!("uses {n} prepare {elapsed:?} {report:?} {setup:?}");
		let mut first = None;
		for trial in 0..if n == 1 { 3 } else { 1 } {
			state.init_zero()?;
			let mut result = None;
			let start = Instant::now();
			let usage = allocation_counter::measure(|| {
				result = Some(owner.run(&mut state, &RunInputs::default()));
			});
			let elapsed = start.elapsed();
			let output = result.or_fail()??;
			let steps = output.steps;
			eprintln!("trial {trial}, steps {steps}, run {elapsed:?} {usage:?}");
			// M†|0> = -i |1>. A million uses of M† give I.
			verify_eq!(state.amplitude(0)?, Complex64::from(f64::from(n != 1)))?;
			verify_eq!(
				state.amplitude(1)?,
				if n == 1 {
					-Complex64::I
				} else {
					Complex64::ZERO
				}
			)?;
			verify_eq!(report, owner.preparation_report())?;
			let cost = (
				steps.checked_sub(n).or_fail()?,
				usage.count_total,
				usage.bytes_total,
				usage.bytes_max,
			);
			verify_eq!(*first.get_or_insert(cost), cost)?;
		}
		Ok((
			report,
			setup.count_total,
			setup.bytes_total,
			setup.bytes_max,
			first.or_fail()?,
		))
	};
	verify_eq!(measure(1)?, measure(1_000_000)?)
}

#[gtest]
fn stale_and_projected_dispatches_are_refused_before_preparation() -> Result<()> {
	use quest_compile::language::vm::direct::prepared::prepare_projected;
	let env = Environment::builder().build()?;
	let build = || invoke! { qubit q; x q; };
	let source = build()?;
	let other = build()?;
	let limits = InterpreterLimits::default();
	let stale = prepare_dispatch(other.verified().runnable().or_fail()?, limits)?;
	let projected = prepare_projected(source.verified().runnable().or_fail()?, limits, &|_, _| {
		false
	})?;
	let _hold = env.resources.reserve(env.memory_budget().bytes())?;
	for dispatch in [stale, projected] {
		verify_true!(matches!(
			env.prepare_checked(source.clone(), &dispatch, None),
			Err(crate::Error::Value(
				"prepared dispatch publication mismatch"
			))
		))?;
	}
	Ok(())
}

#[gtest]
fn exhausted_run_limits_leave_the_register_indeterminate_before_the_first_gate() -> Result<()> {
	use crate::Error::{IndeterminateRegister, StructuredExecution};
	use quest_compile::language::vm::RuntimeCause;
	let env = Environment::builder().build()?;
	let mut owner = prepare(&env, invoke! { qubit q; h q; }?)?;
	let mut vector = env.state_vector(QubitCount::new(1)?)?;
	for limits in [
		InterpreterLimits {
			steps: 0,
			..InterpreterLimits::default()
		},
		InterpreterLimits {
			call_frames: 0,
			..InterpreterLimits::default()
		},
		InterpreterLimits {
			storage_bytes: 0,
			..InterpreterLimits::default()
		},
	] {
		vector.init_zero()?;
		let Err(StructuredExecution(error)) =
			owner.run_with_limits(&mut vector, &RunInputs::default(), limits)
		else {
			return fail!("expected a limit refusal");
		};
		verify_true!(match error.cause {
			RuntimeCause::StepLimit => limits.steps == 0,
			RuntimeCause::FrameLimit => limits.call_frames == 0,
			RuntimeCause::StorageLimit => limits.storage_bytes == 0,
			_ => false,
		})?;
		verify_eq!(
			(error.completed_measurements, error.completed_resets),
			(0, 0)
		)?;
		verify_true!(matches!(vector.amplitude(0), Err(IndeterminateRegister)))?;
	}
	Ok(())
}
