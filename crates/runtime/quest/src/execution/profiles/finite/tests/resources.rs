use super::{
	C, Environment, FiniteOperations, Matrix, Observe, QubitCount, Requests, angle_calls,
	complex_flip, inspect, matrix_routine, progress, select_calls,
};
use crate::Error;
use googletest::prelude::*;
use quest_compile::{
	Angle, Gate, QuantumRegionBuilder, Routine, Unitary,
	language::{
		semantic::CompileLimits,
		vm::{InterpreterLimits, QuantumControl, RuntimeCause},
	},
};
use std::time::Instant;

#[gtest]
fn exact_peak_rejects_one_byte_less_and_retry_keeps_another_owner_live() -> Result<()> {
	let environment = Environment::builder().build()?;
	let mut vector = environment.state_vector(QubitCount::new(4)?)?;
	let before = environment.allocated_bytes();
	let inputs = environment.resources.preparation_inputs()?;
	let mut calls = select_calls(Matrix::Admitted, 2, [true, false])?.to_vec();
	calls.extend(angle_calls()?);
	// The caller already owns its site list. With no remaining budget
	// even the first attempt must refuse before allocating anything.
	let mut zero = inputs;
	zero.available = 0;
	let mut requests = Requests::new(&zero, 4)?;
	let roots = calls.iter().collect::<Vec<_>>();
	let mut failed = None;
	let refusal = allocation_counter::measure(|| {
		failed = Some(FiniteOperations::request(&mut requests, &roots, |_, _| {}));
	});
	verify_true!(matches!(
		failed.or_fail()?,
		Err(Error::Circuit(quest_compile::Error::StorageLimit))
	))?;
	verify_eq!(refusal.count_total, 0)?;
	let prepare = |available| -> crate::Result<_> {
		let mut inputs = inputs;
		inputs.available = available;
		let mut requests = Requests::new(&inputs, 4)?;
		let operations = FiniteOperations::request(&mut requests, &calls, |_, _| {})?;
		Ok((operations, requests.admit()?))
	};
	// The bounded language walk can refuse a byte allowance before
	// reaching the native ledger. Find the first accepted whole budget.
	let mut low = 0usize;
	let mut high = inputs.available;
	while low < high {
		let candidate = low.midpoint(high);
		match prepare(candidate) {
			Ok(_) => high = candidate,
			Err(Error::Budget { .. } | Error::Circuit(quest_compile::Error::StorageLimit)) => {
				low = candidate.checked_add(1).or_fail()?;
			}
			Err(e) => return Err(e.into()),
		}
	}
	let peak = high;
	let short = peak.checked_sub(1).or_fail()?;
	let (mut survivor, first) = prepare(peak)?;
	let report = first.preparation_report();
	let (held, uploads) = first.reserve(&environment.resources)?;
	let pools = first.materialize()?;
	drop(uploads);
	let active = environment.allocated_bytes();
	verify_eq!(active, before.checked_add(report.retained_bytes).or_fail()?)?;
	verify_true!(matches!(
		prepare(short),
		Err(Error::Budget { .. } | Error::Circuit(quest_compile::Error::StorageLimit))
	))?;
	verify_eq!(environment.allocated_bytes(), active)?;
	let (retry, second) = prepare(peak)?;
	verify_eq!(report, second.preparation_report())?;
	let (second_hold, uploads) = second.reserve(&environment.resources)?;
	verify_le!(
		environment.allocated_bytes(),
		active.checked_add(peak).or_fail()?
	)?;
	let mut result = None;
	let transfer = allocation_counter::measure(|| result = Some(second.materialize()));
	let other = result.or_fail()??;
	drop(uploads);
	verify_eq!(transfer.count_total, 0)?;
	verify_eq!(other.matrix_pairs(), report.matrix_pairs)?;
	verify_eq!(other.matrix_variants(), report.matrix_variants)?;
	drop((other, retry, second_hold));
	verify_eq!(environment.allocated_bytes(), active)?;
	let site = survivor.sites().next().or_fail()?;
	vector.x(0)?;
	survivor.run(
		site,
		progress(),
		InterpreterLimits::default(),
		&mut vector,
		&pools,
	)?;
	// (X M X)^2 is i times the identity for the selected control sector.
	verify_eq!(vector.amplitude(1)?, C::I)?;
	drop((pools, survivor, held));
	eprintln!("Finite peak {peak}, retained {report:?}, materialization {transfer:?}");
	verify_eq!(environment.allocated_bytes(), before)
}

#[gtest]
fn one_and_a_million_matrix_uses_share_the_same_preparation_and_warm_storage() -> Result<()> {
	let environment = Environment::builder().build()?;
	let mut vector = environment.state_vector(QubitCount::new(1)?)?;
	let inputs = environment.resources.preparation_inputs()?;
	let matrix = matrix_routine(complex_flip()?)?;
	let caller = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let mut measure = |count| -> Result<_> {
		let call = inspect::bind(
			&caller,
			matrix.repeat(count)?,
			&[caller.qubit(0)?],
			&[],
			&[],
			&[],
		)?;
		let prepare = || -> crate::Result<_> {
			let mut requests = Requests::new(&inputs, 1)?;
			let ops = FiniteOperations::request(&mut requests, &[&call], |_, _| {})?;
			Ok((ops, requests.admit()?))
		};
		let mut result = None;
		let start = Instant::now();
		let allocation = allocation_counter::measure(|| result = Some(prepare()));
		let preparation = start.elapsed();
		let (mut operations, admitted) = result.or_fail()??;
		let report = admitted.preparation_report();
		verify_eq!(report.matrix_pairs, 1)?;
		verify_eq!(report.matrix_variants, 1)?;
		verify_eq!(operations.prepared_routine_profiles(), 1)?;
		let (_hold, uploads) = admitted.reserve(&environment.resources)?;
		let mut native = None;
		let transfer = allocation_counter::measure(|| native = Some(admitted.materialize()));
		let pools = native.or_fail()??;
		drop(uploads);
		verify_eq!(transfer.count_total, 0)?;
		let site = operations.sites().next().or_fail()?;
		let limits = InterpreterLimits {
			steps: count.checked_add(9).or_fail()?,
			..InterpreterLimits::default()
		};
		let checked = operations.check(site, progress(), limits)?;
		verify_eq!(checked.steps(), limits.steps)?;
		let mut elapsed = Vec::new();
		// Replay the one-use case both ways. A single long execution
		// exercises every one of the million native requests.
		let modes: &[bool] = if count == 1 {
			&[false, true, true]
		} else {
			&[true]
		};
		for &warm in modes {
			vector.init_zero()?;
			let mut observed = 0usize;
			let mut run = None;
			let start = Instant::now();
			let usage = allocation_counter::measure(|| {
				let (calls, backend) = operations.backend(site, &mut vector, &pools);
				let mut backend = Observe(backend, |_, _: &[QuantumControl]| {
					observed = observed.saturating_add(1);
				});
				run = Some(if warm {
					calls.run_checked(&checked, &mut backend)
				} else {
					calls.run(site, progress(), limits, &mut backend)
				});
			});
			elapsed.push(start.elapsed());
			verify_eq!(run.or_fail()??, limits.steps)?;
			verify_eq!(observed, count)?;
			verify_eq!(usage.count_total, 0)?;
			// The complex flip has order four. A million uses return |0>.
			verify_eq!(vector.amplitude(0)?, C::from(f64::from(count != 1)))?;
			verify_eq!(vector.amplitude(1)?, C::from(f64::from(count == 1)))?;
		}
		eprintln!(
			"Uses {count}, {report:?}, prepare {preparation:?} {allocation:?}, transfer {transfer:?}, checked {modes:?}, durations {elapsed:?}"
		);
		Ok((
			report,
			allocation.count_total,
			allocation.bytes_total,
			allocation.bytes_max,
		))
	};

	verify_eq!(measure(1)?, measure(1_000_000)?)
}

#[gtest]
fn affine_replay_reuses_the_charged_scratch_across_repetitions() -> Result<()> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(body.parameter("theta")?)?;
	let angle = theta
		.scaled_ratio(2.into(), 3.into())?
		.added(&Angle::pi(1, 7)?)?;
	body.gate(Gate::Rz(angle), &[body.qubit(0)?], &[])?;
	let handle = Routine::<Unitary>::from_region(&body.finish()?, CompileLimits::default())?;
	let mut caller = QuantumRegionBuilder::new(1, 0)?;
	let actual = caller.parameter("actual")?;
	let caller = caller.finish()?;
	let environment = Environment::builder().build()?;
	let mut vector = environment.state_vector(QubitCount::new(1)?)?;
	let mut measure = |count| -> Result<_> {
		let call = inspect::bind(
			&caller,
			handle.repeat(count)?,
			&[caller.qubit(0)?],
			&[],
			&[Angle::parameter(actual)?],
			&[(actual, 3.0)],
		)?;
		let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 1)?;
		let mut ops = FiniteOperations::request(&mut requests, &[&call], |_, _| {})?;
		let admitted = requests.admit()?;
		let (_held, uploads) = admitted.reserve(&environment.resources)?;
		let pools = admitted.materialize()?;
		drop(uploads);
		let site = ops.sites().next().or_fail()?;
		let (calls, _) = ops.backend(site, &mut vector, &pools);
		let scratch = calls.scratch_bytes();
		let limits = InterpreterLimits {
			storage_bytes: scratch,
			..InterpreterLimits::default()
		};
		let short = InterpreterLimits {
			storage_bytes: scratch.checked_sub(1).or_fail()?,
			..limits
		};
		let failure = ops.check(site, progress(), short).err().or_fail()?;
		verify_true!(matches!(failure.cause, RuntimeCause::StorageLimit))?;
		let checked = ops.check(site, progress(), limits)?;
		let mut peaks = [0; 2];
		for warm in [false, true, true] {
			vector.init_zero()?;
			let mut result = None;
			let usage = allocation_counter::measure(|| {
				result = Some(if warm {
					ops.run_checked(&checked, &mut vector, &pools)
				} else {
					ops.run(site, progress(), limits, &mut vector, &pools)
				});
			});
			verify_eq!(result.or_fail()??, checked.steps())?;
			verify_eq!(usage.bytes_current, 0)?;
			verify_le!(usize::try_from(usage.bytes_max)?, scratch)?;
			let peak = peaks.get_mut(usize::from(warm)).or_fail()?;
			*peak = (*peak).max(usage.bytes_max);
			eprintln!("Affine {count}, checked {warm}, scratch {scratch}, {usage:?}");
			// Up to 64 phase multiplications, plus pi and angle rounding.
			let angle = -(1.0 + std::f64::consts::PI / 14.) * f64::from(u32::try_from(count)?);
			let expected = C::cis(angle);
			verify_that!(vector.amplitude(0)?.re, near(expected.re, 1e-13))?;
			verify_that!(vector.amplitude(0)?.im, near(expected.im, 1e-13))?;
			verify_eq!(vector.amplitude(1)?, C::ZERO)?;
		}
		Ok((scratch, peaks))
	};
	verify_eq!(measure(1)?, measure(64)?)
}
