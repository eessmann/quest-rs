use super::{
	C, Error, Invocation, Job, Limits, Placement, PreparedDispatch, RunOutput, StateVector,
	assert_rank_count, invoke, publication, run, sequence, supervise,
};
use crate::{Control, ControlState, Gate, LanguageError, QuantumRegionBuilder, Routine, Unitary};
use googletest::prelude::*;
use quest_compile::language::semantic::CompileLimits;
use std::time::Instant;

// Adjoint construction retains a forwarding definition even for a single
// visit. Replay acts with CX(0,1) followed by CX(1,0), cycling 1 -> 2 -> 3 -> 1.
fn cycle(count: usize) -> crate::Result<(Invocation, PreparedDispatch)> {
	let mut region = QuantumRegionBuilder::new(2, 0)?;
	let a = region.qubit(0)?;
	let b = region.qubit(1)?;
	region.gate(Gate::X, &[a], &[Control::new(b, ControlState::One)])?;
	region.gate(Gate::X, &[b], &[Control::new(a, ControlState::One)])?;
	let cycle = Routine::<Unitary>::from_region(&region.finish()?, CompileLimits::default())
		.map_err(LanguageError::from)?
		.adjoint()
		.repeat(count)
		.map_err(LanguageError::from)?;
	publication(invoke! {
		routine cycle[2] = ${cycle};
		qubit[4] q;
		cycle q[0], q[1];
	}?)
}

// Put a different phase in each high spectator sector. The occupied
// two-bit pattern is never zero, including after a million visits.
fn column(pattern: usize) -> [C; 16] {
	let mut result = [C::ZERO; 16];
	for (block, phase) in result.as_chunks_mut::<4>().0.iter_mut().zip([
		C::new(0.5, 0.),
		C::new(0., 0.5),
		C::new(-0.5, 0.),
		C::new(0., -0.5),
	]) {
		block[pattern] = phase;
	}
	result
}
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Two gates per call with at most a million repeats"
)]
fn run_cycle<'job>(
	job: &Job<'job>,
	state: &mut StateVector<'_, 'job>,
	plan: &crate::distributed::PreparedCoherentProgram<'_, 'job>,
	count: usize,
) -> crate::Result<()> {
	use super::{columns::on_each_rank, storage::measured};
	state.superposition(&column(1))?;
	// Caller entry, block, allocation, two indices, call and return.
	// The forwarding definition checks its call and the child checks two gates.
	let output = RunOutput {
		outputs: Default::default(),
		completed_measurements: 0,
		completed_resets: 0,
		allocated_qubits: 4,
		steps: 7 + 2 + 3 + count * 2,
	};
	let mut times = Vec::new();
	for round in 1..=2 {
		let before = sequence(job)?;
		let start = Instant::now();
		let (result, usage, effect) = measured(plan, state)?;
		let elapsed = start.elapsed();
		let after = sequence(job)?;
		let actual = state.column()?;
		on_each_rank(job, || {
			verify_eq!(after.checked_sub(before), Some(2))?;
			verify_eq!(result, output)?;
			verify_eq!(usage, allocation_counter::AllocationInfo::default())?;
			verify_eq!(effect, allocation_counter::AllocationInfo::default())?;
			verify_eq!(actual, column(1 + (round * count) % 3))
		})?;
		times.push(elapsed);
	}
	// Count native dispatches on a separate replay outside both timers.
	let (output_result, gates) = crate::execution::count_dispatches(|| plan.run(state));
	let result = output_result?;
	let actual = state.column()?;
	on_each_rank(job, || {
		verify_eq!(actual, column(1))?;
		verify_eq!(result, output)?;
		verify_eq!(gates, count * 2)
	})?;
	println!(
		"rank {}/{} count {count} gates {gates} steps {} first/warm {times:?}",
		job.rank(),
		job.ranks(),
		output.steps
	);
	Ok(())
}

fn compare_counts(long: bool) -> Result<()> {
	use super::super::preparation::agreement::calibrate;
	use super::columns::on_each_rank;

	let limits = Limits {
		rank: crate::MemoryBudget::new(1 << 20),
		..Limits::default()
	};
	let (ranks, remaining) = run(Placement::World, limits, |job| {
        let mut state = job.state_vector(4)?;
        let view = job.view();
        let register = view.allocated_bytes();
        let mut first = None;
        for count in [1, 65, 1_000_000] {
            let pair = on_each_rank(job, || Ok(cycle(count)?))?;
            let build = || Ok(pair.clone());
            let peak = calibrate(job, &state, build)?;
            let pressure = view.memory_budget().bytes().checked_sub(peak).ok_or(Error::Overflow)?;
            let short = job.environment.reserve_external_bytes(pressure.checked_add(1).ok_or(Error::Overflow)?)?;
            let refused = job.prepare_coherent(&state, build).err();
            drop(short);
            on_each_rank(job, || {
                verify_eq!(view.allocated_bytes(), register)?;
                verify_true!(matches!(&refused, Some(Error::Circuit(quest_compile::Error::StorageLimit))))
                    .with_failure_message(|| format!("count {count} peak {peak} refusal {refused:?}"))?;
                Ok(())
            })?;
            // Measure only the checked job preparation, excluding construction,
            // calibration, the pressure guard and the sequence probes.
            let exact = job.environment.reserve_external_bytes(pressure)?;
            let before = sequence(job)?;
            let mut result = None;
            let start = Instant::now();
            let setup = allocation_counter::measure(|| result = Some(job.prepare_coherent(&state, build)));
            let elapsed = start.elapsed();
            let after = sequence(job)?;
            drop(exact);
            let plan = result.ok_or(Error::Value("missing preparation"))??;
            let report = plan.preparation_report();
            let rank = job.rank();
            println!("rank {rank}/{} count {count} preparation {elapsed:?} peak {peak} register {register} {report:?} {setup:?}", job.ranks());
            on_each_rank(job, || {
                verify_eq!(after.checked_sub(before), Some(2))?;
                verify_eq!(plan.prepared_routine_profiles(), 2)?;
                verify_eq!(report.static_gates, 2)?;
                verify_eq!(view.allocated_bytes().checked_sub(register), Some(report.retained_bytes))?;
                let current = (peak, report, setup);
                verify_eq!(*first.get_or_insert(current), current)
            })?;
            if count < 1_000_000 || long {
                run_cycle(job, &mut state, &plan, count)?;
            }
            plan.release()?;
            on_each_rank(job, || verify_eq!(view.allocated_bytes(), register))?;
        }
        state.release()?;
        Ok((job.ranks(), view.allocated_bytes()))
    })?.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(remaining, 0)
}

#[gtest]
fn fixed_repetitions_reuse_admission_and_execute_the_entire_cycle() -> Result<()> {
	if !supervise(
		"replay::repeats::fixed_repetitions_reuse_admission_and_execute_the_entire_cycle",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	compare_counts(false)
}

#[gtest]
#[ignore = "first, warm and counted replays of two million native operations per rank"]
fn measure_million_repeats() -> Result<()> {
	use super::super::{CHILD, MpiTest, run_child};
	const NAME: &str = "replay::repeats::measure_million_repeats";
	if std::env::var(CHILD).as_deref() == Ok(NAME) {
		return compare_counts(true);
	}
	for ranks in [1, 2, 4] {
		let mut child = MpiTest::new(ranks, std::time::Duration::from_secs(240))?;
		child.arg("--ignored");
		println!("{}", run_child(NAME, ranks, child)?);
	}
	Ok(())
}
