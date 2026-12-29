//! Count allocations on the Rust driver thread. `QuEST` and MPI allocations
//! outside Rust's global allocator are not visible to this counter.
use super::super::EFFECT;
use super::{
	C, Invocation, Limits, Placement, PreparedDispatch, assert_rank_count, controlled_phase,
	expected_output, invoke, publication, read, run,
};
use crate::{
	Error, RunOutput,
	distributed::{PreparedCoherentProgram, StateVector},
};
use allocation_counter::AllocationInfo;
use googletest::prelude::*;

pub(super) fn measured<'job>(
	plan: &PreparedCoherentProgram<'_, 'job>,
	state: &mut StateVector<'_, 'job>,
) -> crate::Result<(RunOutput, AllocationInfo, AllocationInfo)> {
	EFFECT.set(None);
	let mut result = None;
	let total = allocation_counter::measure(|| result = Some(plan.run(state)));
	let output = result.ok_or(Error::Value("missing run"))??;
	let effect = EFFECT
		.take()
		.ok_or(Error::Value("missing effect measurement"))?;
	Ok((output, total, effect))
}

#[gtest]
fn fixed_phase_allocates_the_output_before_commitment() -> Result<()> {
	if !super::supervise(
		"replay::storage::fixed_phase_allocates_the_output_before_commitment",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, copy, usages) = run(Placement::World, Limits::default(), |job| {
		let mut state = job.state_vector(3)?;
		let mut copy = 0;
		let plan = job.prepare_coherent(&state, || {
			let pair = controlled_phase()?;
			copy = pair.1.output_storage().ok_or(Error::Overflow)?;
			Ok(pair)
		})?;
		state.init_plus()?;
		Ok((
			job.rank(),
			job.ranks(),
			copy,
			[measured(&plan, &mut state)?, measured(&plan, &mut state)?],
		))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	for (i, (output, total, effect)) in usages.into_iter().enumerate() {
		println!("fixed {rank}/{ranks} run {i}: charge {copy}, {total:?}, effect {effect:?}");
		verify_eq!(output, expected_output()?)?;
		verify_gt!(total.bytes_current, 0)?;
		verify_le!(usize::try_from(total.bytes_max)?, copy)?;
		verify_eq!(effect, AllocationInfo::default())?;
	}
	Ok(())
}

#[gtest]
fn a_signed_adjoint_matrix_reuses_its_pair_without_allocating() -> Result<()> {
	use super::super::preparation::agreement::matrices;
	if !super::supervise(
		"replay::storage::a_signed_adjoint_matrix_reuses_its_pair_without_allocating",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (ranks, pairs, runs) = run(Placement::World, Limits::default(), |job| {
		let mut state = job.state_vector(4)?;
		let plan = job.prepare_coherent(&state, || publication(matrices(C::I, true)?))?;
		state.init_plus()?;
		let mut sample = || -> crate::Result<_> {
			let (_, total, effect) = measured(&plan, &mut state)?;
			Ok((total, effect, read::<16>(&state)?))
		};
		Ok((
			job.ranks(),
			plan.preparation_report().matrix_pairs,
			[sample()?, sample()?],
		))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(pairs, 1)?;
	for (round, (total, effect, entries)) in runs.into_iter().enumerate() {
		verify_eq!(total, AllocationInfo::default())?;
		verify_eq!(effect, AllocationInfo::default())?;
		// On q[0] clear the adjoint sends (x,y) to (y,-ix) on q[2].
		// Its square is -i times identity. Every entry is exact.
		for (i, value) in entries.into_iter().enumerate() {
			let rotated = i & 1 == 0 && (i & 4 != 0 || round == 1);
			verify_eq!(
				value,
				if rotated {
					C::new(0., -0.25)
				} else {
					C::new(0.25, 0.)
				}
			)?;
		}
	}
	Ok(())
}

fn affine(count: usize) -> crate::Result<(Invocation, PreparedDispatch)> {
	use crate::{Angle, LanguageError, QuantumRegionBuilder, Routine, Unitary};
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(region.parameter("theta")?)?;
	let phase = theta
		.scaled_ratio(3.into(), 5.into())?
		.added(&Angle::pi(1, 11)?)?;
	region.global_phase(phase, &[])?;
	// The adjoint retains a forwarding definition even with one repetition.
	let delta = Routine::<Unitary>::from_region(
		&region.finish()?,
		quest_compile::language::semantic::CompileLimits::default(),
	)
	.map_err(LanguageError::from)?
	.adjoint()
	.repeat(count)
	.map_err(LanguageError::from)?;
	publication(invoke! {
		routine delta(theta)[1] = ${delta};
		qubit[3] q;
		ctrl @ negctrl @ delta(1.25) q[0], q[2], q[1];
	}?)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "at most 130 normalized phase products"
)]
fn precharged_exact_arithmetic_reuses_bounded_space_on_each_run() -> Result<()> {
	if !super::supervise(
		"replay::storage::precharged_exact_arithmetic_reuses_bounded_space_on_each_run",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, rows) = run(Placement::World, Limits::default(), |job| {
		let mut state = job.state_vector(3)?;
		let mut sample = |count| -> crate::Result<_> {
			let plan = job.prepare_coherent(&state, || affine(count))?;
			state.init_plus()?;
			let mut run_once = || -> crate::Result<_> {
				let (_, total, effect) = measured(&plan, &mut state)?;
				Ok((total, effect, read::<8>(&state)?))
			};
			let row = (plan.preparation_report(), [run_once()?, run_once()?]);
			plan.release()?;
			Ok(row)
		};
		Ok((job.rank(), job.ranks(), [sample(1)?, sample(65)?]))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	let mut peak = None;
	verify_eq!(rows[0].0, rows[1].0)?;
	for (count, (report, runs)) in [1, 65].into_iter().zip(rows) {
		// The VM charges at least 256 KiB for an exact expression. This
		// cannot prevent allocator exhaustion from aborting the MPI job.
		verify_ge!(report.retained_bytes, 256 * 1024)?;
		for (round, (total, effect, entries)) in [1, 2].into_iter().zip(runs) {
			println!(
				"affine {rank}/{ranks} uses {count} run {round}: retained {}, effect {effect:?}",
				report.retained_bytes
			);
			verify_eq!(total, effect)?;
			verify_gt!(effect.count_total, 0)?;
			verify_eq!(effect.bytes_current, 0)?;
			verify_le!(effect.bytes_max, 256 * 1024)?;
			verify_eq!(*peak.get_or_insert(effect.bytes_max), effect.bytes_max)?;
			// -(3 * 1.25 / 5 + pi / 11) on indices 1 and 3. Allow for
			// angle rounding and one binary64 complex product per use.
			let n = f64::from(count * round);
			let phase = C::cis(-n * (0.75 + std::f64::consts::PI / 11.));
			for (i, actual) in entries.into_iter().enumerate() {
				let factor = if matches!(i, 1 | 3) { phase } else { C::ONE };
				verify_le!(
					(actual - factor / 8_f64.sqrt()).norm(),
					n * 8. * f64::EPSILON
				)?;
			}
		}
	}
	Ok(())
}
