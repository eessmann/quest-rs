//! Replay on the actual MPI deployment using only common global readouts.
use super::{Limits, Placement, assert_rank_count, preparation::publication, run, supervise};
use crate::{
	ClassicalValue, Complex64 as C, Error, RunOutput,
	collective::{ExecutionContext, Operation, RejectionCause},
	distributed::{Job, StateVector},
};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::{Invocation, invoke},
	language::{
		classical::{ScalarValue, Width},
		vm::direct::prepared::PreparedDispatch,
	},
};

fn controlled_phase() -> crate::Result<(Invocation, PreparedDispatch)> {
	publication(invoke! {
		gate phased a { gphase(pi / 2); }
		qubit[3] q;
		ctrl @ negctrl @ phased q[0], q[2], q[1];
		output int[64] answer = 6 * 7;
	}?)
}

fn expected_output() -> Result<RunOutput> {
	let answer = ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 42)?);
	Ok(RunOutput {
		outputs: [("answer".into(), answer)].into(),
		completed_measurements: 0,
		completed_resets: 0,
		allocated_qubits: 3,
		// Caller entry, block, allocation, three indices, call, two
		// literals, multiply, store, return. The gate adds entry, block,
		// three angle operations, phase, dispatch, return and replay.
		steps: 12 + 9,
	})
}

fn sequence(job: &Job<'_>) -> crate::Result<u64> {
	job.environment
		.step(Operation::ReserveExternalBytes, &[], |step| {
			step.commit((), |(), effect| Ok(effect.sequence().get()))
		})
}

fn read<const N: usize>(state: &StateVector<'_, '_>) -> crate::Result<[C; N]> {
	let mut entries = [C::ZERO; N];
	for (index, entry) in entries.iter_mut().enumerate() {
		*entry = state.amplitude(index)?;
	}
	Ok(entries)
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "normalized three-qubit state"
)]
fn check_phase(entries: [C; 8], phase: C) -> Result<()> {
	for (index, actual) in entries.into_iter().enumerate() {
		// q[0] set and q[2] clear. The phase acts on both values of q[1].
		let factor = if matches!(index, 1 | 3) {
			phase
		} else {
			C::ONE
		};
		// Allow binary64 rounding in normalization and two phase products.
		verify_le!((actual - factor / 8_f64.sqrt()).norm(), 8. * f64::EPSILON)
			.with_failure_message(|| format!("index {index}, phase {phase}"))?;
	}
	Ok(())
}

#[gtest]
fn the_same_plan_acts_on_the_incoming_state_and_a_matching_replacement() -> Result<()> {
	if !supervise(
		"replay::the_same_plan_acts_on_the_incoming_state_and_a_matching_replacement",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (ranks, probes, outputs, once, twice, other) =
		run(Placement::World, Limits::default(), |job| {
			let mut state = job.state_vector(3)?;
			state.init_plus()?;
			let start = sequence(job)?;
			let plan = job.prepare_coherent(&state, controlled_phase)?;
			let prepared = sequence(job)?;
			let cold = plan.run(&mut state)?;
			let ran = sequence(job)?;
			let once = read(&state)?;
			let retry = sequence(job)?;
			let warm = plan.run(&mut state)?;
			let repeated = sequence(job)?;
			let twice = read(&state)?;
			state.release()?;
			let mut replacement = job.state_vector(3)?;
			replacement.init_plus()?;
			let other = plan.run(&mut replacement)?;
			Ok((
				job.ranks(),
				[(start, prepared), (prepared, ran), (retry, repeated)],
				[cold, warm, other],
				once,
				twice,
				read(&replacement)?,
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	for (before, after) in probes {
		verify_eq!(after.checked_sub(before), Some(2))?;
	}
	for result in outputs {
		verify_eq!(result, expected_output()?)?;
	}
	check_phase(once, C::I)?;
	check_phase(twice, -C::ONE)?;
	check_phase(other, C::I)
}

#[gtest]
fn different_selections_reject_before_effects_even_with_equivalent_plans() -> Result<()> {
	if !supervise(
		"replay::different_selections_reject_before_effects_even_with_equivalent_plans",
		&[2, 4],
	)? {
		return Ok(());
	}
	let (ranks, errors, charges, before, after, first, second) =
		run(Placement::World, Limits::default(), |job| {
			let mut a = job.state_vector(3)?;
			let mut b = job.state_vector(3)?;
			a.init_plus()?;
			b.init_plus()?;
			let one = job.prepare_coherent(&a, controlled_phase)?;
			let two = job.prepare_coherent(&a, controlled_phase)?;
			let live = job.view().allocated_bytes();
			let before = [read(&a)?, read(&b)?];
			let owner = if job.rank() == 0 { &one } else { &two };
			let different_plan = owner.run(&mut a);
			let after_plan = job.view().allocated_bytes();
			let after = [read(&a)?, read(&b)?];
			one.run(&mut a)?;
			let first = read(&a)?;
			let selected = if job.rank() == 0 { &mut a } else { &mut b };
			let different_register = two.run(selected);
			let after_register = job.view().allocated_bytes();
			let unchanged = [read(&a)?, read(&b)?];
			two.run(&mut b)?;
			Ok((
				job.ranks(),
				[different_plan, different_register],
				[live, after_plan, after_register],
				[before, [first, before[1]]],
				[after, unchanged],
				first,
				read(&b)?,
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	for error in errors {
		let Err(Error::Rejected(refusal)) = error else {
			return fail!("expected a selection mismatch, got {error:?}");
		};
		verify_eq!(refusal.operation(), Operation::Run)?;
		verify_eq!(refusal.cause(), RejectionCause::CommonInputsDiffer)?;
	}
	verify_eq!(charges, [charges[0]; 3])?;
	verify_eq!(after, before)?;
	check_phase(first, C::I)?;
	check_phase(second, C::I)
}
