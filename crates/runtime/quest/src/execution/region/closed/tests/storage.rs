use super::{
	C, ClosedCalls, Environment, Error, NumericalStamp, QuantumRegionBuilder, QubitCount, Requests,
	RoutineWork, committed, complex_flip, inspect, matrix_routine,
};
use googletest::prelude::*;
use std::time::Instant;

#[gtest]
fn a_million_visits_share_the_peak_and_survive_a_second_admission_failure() -> Result<()> {
	compare_visits(false)
}

#[gtest]
#[ignore = "explicit cold and warm timing of two million live native operations"]
fn time_a_million_visits_cold_and_warm() -> Result<()> {
	compare_visits(true)
}

fn compare_visits(long_run: bool) -> Result<()> {
	let env = Environment::builder().build()?;
	let mut vector = env.state_vector(QubitCount::new(1)?)?;
	let before = env.allocated_bytes();
	let inputs = env.resources.preparation_inputs()?;
	let caller = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let source = matrix_routine(complex_flip()?)?;
	let mut measure = |count: usize| -> Result<_> {
		let call = inspect::bind(
			&caller,
			source.repeat(count)?,
			&[caller.qubit(0)?],
			&[],
			&[],
			&[],
		)?;
		let prepare = |available| -> crate::Result<_> {
			let mut inputs = inputs;
			inputs.available = available;
			let mut requests = Requests::new(&inputs, 1)?;
			let (calls, work) =
				ClosedCalls::request(&mut requests, &[&call], 1, RoutineWork::default())?;
			Ok((calls, work, requests.admit()?))
		};
		let mut outcome = None;
		let start = Instant::now();
		let allocations = allocation_counter::measure(|| outcome = Some(prepare(inputs.available)));
		let setup = start.elapsed();
		let (mut calls, work, active) = outcome.or_fail()??;
		let report = active.preparation_report();
		verify_eq!(work.dispatches(), count)?;
		verify_eq!(calls.prepared_routine_profiles(), 1)?;
		verify_eq!((report.matrix_pairs, report.matrix_variants), (1, 1))?;
		let (held, uploads) = active.reserve(&env.resources)?;
		let stamp = NumericalStamp::new(&env.resources, 1, &active, &inputs, None);
		let pools = active.materialize()?;
		drop(uploads);
		let live = env.allocated_bytes();
		verify_eq!(live.checked_sub(before), Some(report.retained_bytes))?;
		// Include all temporary storage during grouping, even if the
		// language limit is reached before the native ledger.
		let (mut low, mut high) = (0usize, env.resources.preparation_inputs()?.available);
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
		let guard = env.resources.reserve(
			env.resources
				.preparation_inputs()?
				.available
				.checked_sub(short)
				.or_fail()?,
		)?;
		verify_true!(matches!(
			prepare(env.resources.preparation_inputs()?.available),
			Err(Error::Budget { .. } | Error::Circuit(quest_compile::Error::StorageLimit))
		))?;
		drop(guard);
		verify_eq!(live, env.allocated_bytes())?;
		let (_, _, retry) = prepare(peak)?;
		verify_eq!(retry.preparation_report(), report)?;
		let (other, uploads) = retry.reserve(&env.resources)?;
		let again = retry.materialize()?;
		drop((uploads, again, other));
		verify_eq!(env.allocated_bytes(), live)?;
		for warm in [false, true]
			.into_iter()
			.filter(|_| count < 1_000_000 || long_run)
		{
			vector.init_zero()?;
			let start = Instant::now();
			let effect = committed(&env, &mut vector, &stamp, &mut calls, &pools)?;
			let elapsed = start.elapsed();
			verify_eq!(effect.count_total, 0)?;
			// M^2=iI, so a million applications return the initial state.
			verify_eq!(
				vector.amplitude(0)?,
				C::from(f64::from(count.is_multiple_of(4)))
			)?;
			verify_eq!(vector.amplitude(1)?, C::from(f64::from(count % 4 == 1)))?;
			eprintln!("Visits {count}, warm {warm}, {elapsed:?}, {effect:?}");
		}
		drop((pools, calls, held));
		verify_eq!(env.allocated_bytes(), before)?;
		eprintln!("Visits {count}, {report:?}, peak {peak}, setup {setup:?}, {allocations:?}");
		Ok((
			peak,
			report,
			allocations.bytes_max,
			allocations.bytes_total,
			allocations.count_total,
		))
	};
	let single = measure(1)?;
	verify_eq!(single, measure(65)?)?;
	verify_eq!(single, measure(1_000_000)?)
}

#[gtest]
fn committed_affine_replay_reuses_the_peak_across_bindings_and_repetitions() -> Result<()> {
	use quest_compile::{
		Angle, Control, ControlState, Gate, Routine, Unitary, language::semantic::CompileLimits,
	};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(builder.parameter("theta")?)?;
	let angle = theta
		.scaled_ratio(2.into(), 3.into())?
		.added(&Angle::pi(1, 7)?)?;
	builder.gate(Gate::Rz(angle.clone()), &[builder.qubit(0)?], &[])?;
	builder.global_phase(angle, &[])?;
	let limits = CompileLimits::default();
	let leaf = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let shared = leaf.select(&leaf, limits)?;
	let mut caller = QuantumRegionBuilder::new(3, 0)?;
	let actual = caller.parameter("actual")?;
	let caller = caller.finish()?;
	let env = Environment::builder().build()?;
	let mut vector = env.state_vector(QubitCount::new(3)?)?;
	let mut measure = |count| -> Result<_> {
		let bind = |gate: Routine<Unitary>, x| -> Result<_> {
			Ok(inspect::bind(
				&caller,
				gate.repeat(count)?,
				&[caller.qubit(2)?, caller.qubit(0)?],
				&[Control::new(caller.qubit(1)?, ControlState::Zero)],
				&[Angle::parameter(actual)?],
				&[(actual, x)],
			)?)
		};
		let sites = [bind(shared.clone(), 3.)?, bind(shared.adjoint(), -0.)?];
		let inputs = env.resources.preparation_inputs()?;
		let mut requests = Requests::new(&inputs, 3)?;
		let (mut calls, work) =
			ClosedCalls::request(&mut requests, &sites, 1, RoutineWork::default())?;
		// Two sites. Each runs Rz and a phase under two negative
		// controls in one arm and one negative in the other.
		verify_eq!(work.dispatches(), 20 * count)?;
		let admitted = requests.admit()?;
		let report = admitted.preparation_report();
		let (_hold, uploads) = admitted.reserve(&env.resources)?;
		let stamp = NumericalStamp::new(&env.resources, 3, &admitted, &inputs, None);
		let pools = admitted.materialize()?;
		drop(uploads);
		let mut peak = 0;
		for column in 0..8 {
			vector.init_zero()?;
			for bit in 0..3 {
				if column & (1 << bit) != 0 {
					vector.x(bit)?;
				}
			}
			let usage = committed(&env, &mut vector, &stamp, &mut calls, &pools)?;
			verify_gt!(usage.count_total, 0)?;
			verify_eq!(usage.bytes_current, 0)?;
			verify_le!(usize::try_from(usage.bytes_max)?, report.retained_bytes)?;
			peak = peak.max(usage.bytes_max);
			if column <= 1 {
				eprintln!(
					"Affine uses {count}, warm {}, {report:?}, {usage:?}",
					column != 0
				);
			}
			// The two affine angles differ by 2. Rz and global phase together
			// give one or three radians per iteration in the active sector.
			let angle = if column & 2 != 0 {
				0.
			} else if column & 4 == 0 {
				1.
			} else {
				3.
			};
			let value = C::cis(angle * f64::from(u32::try_from(count)?));
			for row in 0..8 {
				let expected = if row == column { value } else { C::ZERO };
				// Four complex multiplications on the selected arm, allowing
				// four ulps each for angle rounding and accumulated error.
				verify_that!(
					(vector.amplitude(row)? - expected).norm(),
					le(16. * f64::from(u32::try_from(count)?) * f64::EPSILON)
				)?;
			}
		}
		Ok((peak, report))
	};
	verify_eq!(measure(1)?, measure(64)?)
}
