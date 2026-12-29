#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "columns have at most sixteen coordinates, lengths are known, and probes subtract small constants from usize::MAX"
)]
use super::{ClosedCalls, RoutineWork};
use crate::{
	Complex64 as C, Environment, Error, QubitCount, Register, StateVector,
	collective::{ExecutionContext, Operation},
	execution::profiles::tests::{complex_flip, matrix_routine},
	preparation::{NumericalStamp, Pools, RegisterShape, Requests},
};
use googletest::prelude::*;
use quest_compile::{
	Angle, Control, ControlState, Gate, MatrixPolicy, Numerical, QuantumRegionBuilder, Routine,
	Unitary,
	language::{routine::inspect, semantic::CompileLimits},
};

#[gtest]
fn shared_signed_calls_count_native_dispatches_on_each_actual_visit() -> Result<()> {
	let env = Environment::builder().build()?;
	let mut body = QuantumRegionBuilder::new(2, 0)?;
	let (a, b) = (body.qubit(0)?, body.qubit(1)?);
	body.gate(
		Gate::U {
			theta: Angle::radians(0.2)?,
			phi: Angle::radians(0.3)?,
			lambda: Angle::radians(0.4)?,
		},
		&[b],
		&[Control::new(a, ControlState::Zero)],
	)?;
	body.global_phase(Angle::radians(0.1)?, &[Control::new(b, ControlState::Zero)])?;
	body.gate(Gate::Sx, &[a], &[])?;
	body.barrier(&[a, b])?;
	let source = Routine::<Numerical>::from_bound(
		&body.finish()?.bind(&[])?,
		1e-12,
		MatrixPolicy::default(),
		CompileLimits::default(),
	)?;
	let caller = QuantumRegionBuilder::new(4, 0)?.finish()?;
	let bind = |gate, index, sign| {
		inspect::bind(
			&caller,
			gate,
			&[caller.qubit(2)?, caller.qubit(0)?],
			&[Control::new(caller.qubit(index)?, sign)],
			&[],
			&[],
		)
	};
	let calls = [
		bind(source.clone(), 3, ControlState::Zero)?,
		bind(source.adjoint(), 1, ControlState::One)?,
		bind(source.repeat(3)?, 1, ControlState::Zero)?,
		bind(source.repeat(0)?, 3, ControlState::One)?,
	];
	// One negative outer sign gives U=16, scalar phase=5, Sx=4.
	// The positive outer sign gives 10, 3 and 2. The fence emits nothing.
	for (length, expected) in [(2, 40), (4, 115)] {
		let mut requests = Requests::new(&env.resources.preparation_inputs()?, 4)?;
		let (_, work) =
			ClosedCalls::request(&mut requests, &calls[..length], 1, RoutineWork::default())?;
		verify_eq!(work.dispatches(), expected)?;
	}
	Ok(())
}

fn single(gate: Gate) -> Result<Routine<Numerical>> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	body.gate(gate, &[body.qubit(0)?], &[])?;
	Ok(Routine::<Numerical>::from_bound(
		&body.finish()?.bind(&[])?,
		0.,
		MatrixPolicy::default(),
		CompileLimits::default(),
	)?)
}

#[gtest]
fn one_amplitude_per_rank_distinguishes_diagonals_toggles_and_zero_visits() -> Result<()> {
	use ControlState::{One, Zero};
	let env = Environment::builder().build()?;
	let caller = QuantumRegionBuilder::new(2, 0)?.finish()?;
	let native = complex_flip()?.admit_unitary(0., MatrixPolicy::default(), 64)?;
	for (routine, sign, max_ranks) in [
		(single(Gate::S)?, One, 4),
		(single(Gate::S)?, Zero, 2),
		(single(Gate::H)?, One, 2),
		(single(Gate::H)?.repeat(0)?, Zero, 4),
		(matrix_routine(complex_flip()?)?, Zero, 1),
		(matrix_routine(native)?, Zero, 2),
		(
			matrix_routine(quest_compile::NumericalOperator::from_fn(
				2,
				MatrixPolicy::default(),
				|row, column| if row == column { C::I } else { C::ZERO },
			)?)?,
			Zero,
			4,
		),
	] {
		let call = inspect::bind(
			&caller,
			routine,
			&[caller.qubit(0)?],
			&[Control::new(caller.qubit(1)?, sign)],
			&[],
			&[],
		)?;
		for ranks in [1, 2, 4] {
			let mut requests = Requests::new(&env.resources.preparation_inputs()?, 2)?;
			let result =
				ClosedCalls::request(&mut requests, &[&call], ranks, RoutineWork::default());
			if ranks <= max_ranks {
				result?;
				requests.admit()?;
			} else {
				verify_true!(matches!(result, Err(Error::Unsupported(_))))?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn aggregate_body_work_and_native_dispatches_have_separate_overflow_checks() -> Result<()> {
	let env = Environment::builder().build()?;
	let caller = QuantumRegionBuilder::new(2, 0)?.finish()?;
	let id = single(Gate::Id)?;
	let sx = single(Gate::Sx)?;
	let inputs = env.resources.preparation_inputs()?;
	let request = |source: Routine<Numerical>, work| -> crate::Result<_> {
		let mut requests = Requests::new(&inputs, 2)?;
		let wires = [caller.qubit(0)?, caller.qubit(1)?];
		let targets = &wires[..source.num_qubits()];
		let call = inspect::bind(&caller, source, targets, &[], &[], &[])?;
		let (_, next) = ClosedCalls::request(&mut requests, &[call], 1, work)?;
		requests.admit()?;
		Ok(next)
	};
	// One binding and one invocation debit per stage, then one per leaf.
	let first = request(id.clone(), RoutineWork::default())?;
	let exact = request(id.repeat(usize::MAX - 5)?, first)?;
	verify_eq!(exact.dispatches(), 0)?;
	verify_true!(matches!(
		request(id.repeat(usize::MAX - 4)?, first),
		Err(Error::Overflow)
	))?;
	verify_true!(matches!(
		request(id.repeat(usize::MAX - 1)?, RoutineWork::default()),
		Err(Error::Overflow)
	))?;
	// Sx is two native operations per leaf. Its VM work still fits.
	let half = usize::MAX / 2;
	let ok = request(sx.repeat(half)?, RoutineWork::default())?;
	verify_eq!(ok.dispatches(), usize::MAX - 1)?;
	verify_true!(matches!(request(sx.clone(), ok), Err(Error::Overflow)))?;
	verify_true!(matches!(
		request(sx.repeat(half + 1)?, RoutineWork::default()),
		Err(Error::Overflow)
	))?;
	// A zero caller suppresses even an unrepresentable nested replay.
	let huge = sx.repeat(usize::MAX)?;
	let zero = huge.select(&huge, CompileLimits::default())?.repeat(0)?;
	verify_eq!(request(zero, RoutineWork::default())?.dispatches(), 0)?;
	Ok(())
}

#[gtest]
fn later_adjoint_binding_keeps_the_scalar_failure_even_under_zero() -> Result<()> {
	use quest_compile::language::{classical::ValueError, vm::RuntimeCause};
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(body.parameter("theta")?)?;
	body.gate(
		Gate::Rz(theta.scaled_ratio(2.into(), 1.into())?),
		&[body.qubit(0)?],
		&[],
	)?;
	let limits = CompileLimits::default();
	let leaf =
		Routine::<Numerical>::from_region(&body.finish()?, 0., MatrixPolicy::default(), limits)?;
	let source = leaf.select(&leaf, limits)?.adjoint();
	let mut caller = QuantumRegionBuilder::new(2, 0)?;
	let parameter = caller.parameter("actual")?;
	let caller = caller.finish()?;
	let env = Environment::builder().build()?;
	let vector = env.state_vector(QubitCount::new(2)?)?;
	let before = env.resources.allocated_bytes();
	for repeat in [0, 1, 1_000_000] {
		let bind = |angle| -> Result<_> {
			Ok(inspect::bind(
				&caller,
				source.repeat(repeat)?,
				&[caller.qubit(1)?, caller.qubit(0)?],
				&[],
				&[Angle::parameter(parameter)?],
				&[(parameter, angle)],
			)?)
		};
		let mut requests = Requests::new(&env.resources.preparation_inputs()?, 2)?;
		let calls = [bind(0.5)?, bind(f64::MAX)?];
		let Err(Error::StructuredExecution(error)) =
			ClosedCalls::request(&mut requests, &calls, 1, RoutineWork::default())
		else {
			return fail!("expected the second site's nonfinite angle");
		};
		verify_true!(matches!(
			error.cause,
			RuntimeCause::Value(ValueError::NonFinite)
		))?;
		verify_eq!(error.instruction, Some(1))?;
		verify_eq!(env.resources.allocated_bytes(), before)?;
		verify_eq!(vector.amplitude(0)?, C::ONE)?;
		let mut requests = Requests::new(&env.resources.preparation_inputs()?, 2)?;
		ClosedCalls::request(
			&mut requests,
			&[bind(0.5)?, bind(-0.5)?],
			1,
			RoutineWork::default(),
		)?;
		requests.admit()?;
	}
	Ok(())
}

#[gtest]
fn checked_angle_refusal_keeps_the_original_coefficient_limit_and_location() -> Result<()> {
	use quest_compile::language::{angle, symbolic, vm::RuntimeCause};
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(body.parameter("theta")?)?;
	// 10^4770 fits in 16,384 bits. Binding 2^-1074 raises the exact
	// denominator above the expression's coefficient limit.
	let angle = theta.scaled_ratio(1.into(), format!("1{}", "0".repeat(4770)).parse()?)?;
	body.gate(Gate::Rz(angle), &[body.qubit(0)?], &[])?;
	let source = Routine::<Numerical>::from_region(
		&body.finish()?,
		0.,
		MatrixPolicy::default(),
		CompileLimits::default(),
	)?;
	let mut caller = QuantumRegionBuilder::new(1, 0)?;
	let actual = caller.parameter("actual")?;
	let caller = caller.finish()?;
	let call = inspect::bind(
		&caller,
		source,
		&[caller.qubit(0)?],
		&[],
		&[Angle::parameter(actual)?],
		&[(actual, f64::from_bits(1))],
	)?;
	let env = Environment::builder().build()?;
	let mut requests = Requests::new(&env.resources.preparation_inputs()?, 1)?;
	let error = ClosedCalls::request(&mut requests, &[call], 1, RoutineWork::default())
		.err()
		.or_fail()?;
	let Error::StructuredExecution(error) = error else {
		return fail!("expected a located VM limit, got {error:?}");
	};
	verify_true!(matches!(
		error.cause,
		RuntimeCause::Angle(angle::Error::Symbolic(symbolic::Error::Exact(
			symbolic::ExactError::CoefficientLimit
		)))
	))?;
	verify_true!(
		std::error::Error::source(error.runtime())
			.or_fail()?
			.is::<angle::Error>()
	)?;
	verify_eq!(error.instruction, Some(0))?;
	Ok(())
}

pub fn committed(
	env: &Environment,
	vector: &mut Register<'_, StateVector>,
	stamp: &NumericalStamp<'_>,
	calls: &mut ClosedCalls,
	pools: &Pools,
) -> crate::Result<allocation_counter::AllocationInfo> {
	env.step(Operation::QsvtRun, &[], |step| {
		let token = stamp.admit_run(RegisterShape::of(vector), &env.resources.fingerprint()?)?;
		step.commit(token, |token, effect| {
			let vector = effect.register(vector);
			let mut outcome = Ok(());
			let usage = allocation_counter::measure(|| {
				outcome = stamp
					.verify_token(&token, RegisterShape::of(vector))
					.and_then(|()| vector.run_admitted(|state| calls.execute(state, pools)));
			});
			outcome?;
			Ok(usage)
		})
	})
}

#[gtest]
fn closed_select_keeps_phase_order_and_spectators_in_every_column() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let env = Environment::builder().build()?;
	let mut outside = QuantumRegionBuilder::new(1, 0)?;
	outside.gate(Gate::X, &[outside.qubit(0)?], &[])?;
	let limits = CompileLimits::default();
	let x = Routine::<Unitary>::from_region(&outside.finish()?, limits)?;
	let zero = matrix_routine(complex_flip()?)?.conjugated_by(&x, limits)?;
	let mut one = QuantumRegionBuilder::new(1, 0)?;
	let target = one.qubit(0)?;
	one.gate(Gate::H, &[target], &[])?;
	one.gate(Gate::X, &[target], &[])?;
	one.global_phase(Angle::radians(0.31)?, &[])?;
	let one = Routine::<Unitary>::from_region(&one.finish()?, limits)?;
	let source = zero.select(&one, limits)?;
	let caller = QuantumRegionBuilder::new(4, 0)?.finish()?;
	let check = |shift: usize, repeat: usize, positive: bool, adjoint: bool| -> Result<()> {
		let mut vector = env.state_vector(QubitCount::new(4)?)?;
		let handle = if adjoint {
			source.adjoint()
		} else {
			source.clone()
		};
		let sign = if positive {
			ControlState::One
		} else {
			ControlState::Zero
		};
		let [t, s, c] = [2, 0, 3].map(|q| (q + shift) % 4);
		let call = inspect::bind(
			&caller,
			handle.repeat(repeat)?,
			&[caller.qubit(t)?, caller.qubit(s)?],
			&[Control::new(caller.qubit(c)?, sign)],
			&[],
			&[],
		)?;
		let inputs = env.resources.preparation_inputs()?;
		let mut requests = Requests::new(&inputs, 4)?;
		let (mut calls, work) =
			ClosedCalls::request(&mut requests, &[call], 1, RoutineWork::default())?;
		// Two outer X, one matrix, H, X and one phase with two
		// extra toggles when the outer control is negative.
		verify_eq!(work.dispatches(), repeat * if positive { 6 } else { 8 })?;
		let active = requests.admit()?;
		let (_hold, uploads) = active.reserve(&env.resources)?;
		let stamp = NumericalStamp::new(&env.resources, 4, &active, &inputs, None);
		let pools = active.materialize()?;
		drop(uploads);
		for input in 0..16 {
			vector.init_zero()?;
			for bit in 0..4 {
				if input & (1 << bit) != 0 {
					vector.x(bit)?;
				}
			}
			let usage = committed(&env, &mut vector, &stamp, &mut calls, &pools)?;
			verify_eq!(usage.count_total, 0)?;
			let mut pair = if input & (1 << t) == 0 {
				[C::ONE, C::ZERO]
			} else {
				[C::ZERO, C::ONE]
			};
			if (input & (1 << c) != 0) == positive {
				for _ in 0..repeat {
					let [a, b] = pair;
					pair = match (input & (1 << s) != 0, adjoint) {
						(false, false) => [b, C::I * a],
						(false, true) => [-C::I * b, a],
						(true, inverse) => {
							let scale = C::from_polar(
								std::f64::consts::FRAC_1_SQRT_2,
								if inverse { -0.31 } else { 0.31 },
							);
							if inverse {
								[(a + b) * scale, (b - a) * scale]
							} else {
								[(a - b) * scale, (a + b) * scale]
							}
						}
					};
				}
			}
			for row in 0..16 {
				let expected = if (row ^ input) & !(1 << t) == 0 {
					pair[(row >> t) & 1]
				} else {
					C::ZERO
				};
				// At most four H and four phase gates. Allow four ulps
				// per gate for normalization and complex arithmetic.
				verify_that!(
					(vector.amplitude(row)? - expected).norm(),
					le(32. * f64::EPSILON)
				)?;
			}
		}
		Ok(())
	};
	check(0, 1, true, false)?;
	check(1, 1, false, true)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(0usize..4, 0usize..5, proptest::prelude::any::<[bool; 2]>()),
		|(shift, repeat, [positive, adjoint])| {
			check(shift, repeat, positive, adjoint).map_err(|e| TestCaseError::fail(e.to_string()))
		},
	)?;
	Ok(())
}

mod storage;
