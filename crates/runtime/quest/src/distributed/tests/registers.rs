//! End-to-end register checks on a fresh MPI world per fixture.
use super::{Limits, Placement, assert_rank_count, run, supervise};
use crate::Complex64;
use googletest::prelude::*;

#[gtest]
fn zero_replaces_an_existing_state_on_the_group_deployment() -> googletest::Result<()> {
	if !supervise(
		"registers::zero_replaces_an_existing_state_on_the_group_deployment",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, deployment, norm, before, after) =
		run(Placement::World, Limits::default(), |job| {
			let mut state = job.state_vector(4)?;
			state.init_plus()?;
			let before = state.amplitude(15)?;
			state.init_zero()?;
			let mut after = [Complex64::default(); 16];
			for (index, amplitude) in after.iter_mut().enumerate() {
				*amplitude = state.amplitude(index)?;
			}
			Ok((
				job.rank(),
				job.ranks(),
				state.deployment(),
				state.total_probability()?,
				before,
				after,
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_that!(deployment.rank(), eq(rank))?;
	verify_that!(deployment.nodes(), eq(ranks))?;
	verify_that!(deployment.distributed(), eq(ranks > 1))?;
	verify_that!(
		deployment.local_amplitudes(),
		eq(16_u64.checked_div(u64::try_from(ranks)?).or_fail()?)
	)?;
	verify_that!(deployment.width(), eq(4))?;
	// All nonzero entries here are exactly representable powers of two.
	verify_that!(before, eq(Complex64::new(0.25, 0.)))?;
	verify_that!(norm, eq(1.))?;
	let mut expected = [Complex64::default(); 16];
	expected[0] = Complex64::new(1., 0.);
	verify_that!(after, eq(expected))
}

#[gtest]
fn early_release_keeps_older_and_newer_registers_usable() -> googletest::Result<()> {
	if !supervise(
		"registers::early_release_keeps_older_and_newer_registers_usable",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (ranks, a, ab, abc, ac, c, empty, first, last) =
		run(Placement::World, Limits::default(), |job| {
			let mut first = job.state_vector(4)?;
			first.init_plus()?;
			let a = job.view().allocated_bytes();
			let middle = job.state_vector(5)?;
			let ab = job.view().allocated_bytes();
			let mut last = job.state_vector(6)?;
			last.init_zero()?;
			let abc = job.view().allocated_bytes();
			middle.release()?;
			let ac = job.view().allocated_bytes();
			let x = first.amplitude(1)?;
			first.release()?;
			let c = job.view().allocated_bytes();
			let y = last.amplitude(1)?;
			last.release()?;
			Ok((
				job.ranks(),
				a,
				ab,
				abc,
				ac,
				c,
				job.view().allocated_bytes(),
				x,
				y,
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_that!(ab, gt(a))?;
	verify_that!(abc, gt(ab))?;
	verify_that!(abc.checked_sub(ab), some(eq(c)))?;
	verify_that!(ac.checked_sub(a), some(eq(c)))?;
	verify_that!(empty, eq(0))?;
	verify_that!(first, eq(Complex64::new(0.25, 0.)))?;
	verify_that!(last, eq(Complex64::new(0., 0.)))
}

#[gtest]
fn a_refused_width_preserves_earlier_state_and_all_charges() -> googletest::Result<()> {
	if !supervise(
		"registers::a_refused_width_preserves_earlier_state_and_all_charges",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, charges, local, unequal, small, amplitude) =
		run(Placement::World, Limits::default(), |job| {
			let mut previous = job.state_vector(4)?;
			previous.init_plus()?;
			let start = job.view().allocated_bytes();
			let local = job.state_vector(if job.rank() == 0 { 0 } else { 4 }).err();
			let after_local = job.view().allocated_bytes();
			let unequal = if job.ranks() > 1 {
				job.state_vector(if job.rank() == 0 { 4 } else { 5 }).err()
			} else {
				None
			};
			let after_unequal = job.view().allocated_bytes();
			let small = if job.ranks() > 2 {
				job.state_vector(1).err()
			} else {
				None
			};
			let after_small = job.view().allocated_bytes();
			let mut next = job.state_vector(4)?;
			next.init_zero()?;
			next.release()?;
			Ok((
				job.rank(),
				job.ranks(),
				[
					start,
					after_local,
					after_unequal,
					after_small,
					job.view().allocated_bytes(),
				],
				local,
				unequal,
				small,
				previous.amplitude(15)?,
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	if rank == 0 {
		verify_that!(local, some(pat!(crate::Error::QubitCount(eq(&0)))))?;
	} else {
		verify_that!(
			matches!(local, Some(crate::Error::Rejected(e)) if e.cause() == crate::collective::RejectionCause::AnotherRank),
			eq(true)
		)?;
	}
	if ranks > 1 {
		verify_that!(
			matches!(unequal, Some(crate::Error::Rejected(e)) if e.cause() == crate::collective::RejectionCause::CommonInputsDiffer),
			eq(true)
		)?;
	}
	if ranks > 2 {
		verify_that!(
			matches!(
				small,
				Some(crate::Error::Value(
					"distributed register requires an amplitude per rank"
				))
			),
			eq(true)
		)?;
	}
	verify_that!(charges, each(eq(charges[0])))?;
	verify_that!(amplitude, eq(Complex64::new(0.25, 0.)))
}

#[gtest]
fn simultaneous_registers_need_their_full_rank_and_node_allowance() -> googletest::Result<()> {
	use crate::{Error, MemoryBudget, collective::RejectionCause};
	const NAME: &str = "registers::simultaneous_registers_need_their_full_rank_and_node_allowance";
	const LIMIT: &str = "QUEST_TEST_REGISTER_LIMIT";
	const NODE: &str = "QUEST_TEST_NODE_LIMIT";
	if std::env::var(super::CHILD).as_deref() != Ok(NAME) {
		// Measure the public charge in a separate process. This includes
		// job storage without assuming a particular representation.
		for (ranks, node) in [(1, "yes"), (2, "no")] {
			let output = super::launch(NAME, ranks, &[])?;
			let bytes = output
				.split_once("charge=")
				.or_fail()?
				.1
				.split_whitespace()
				.next()
				.or_fail()?
				.parse::<usize>()?;
			let exact = bytes.checked_mul(2).or_fail()?;
			for (limit, fits) in [(exact, "yes"), (exact.checked_sub(1).or_fail()?, "no")] {
				super::launch(
					NAME,
					ranks,
					&[
						(LIMIT, &limit.to_string()),
						(NODE, node),
						("QUEST_TEST_REGISTER_FITS", fits),
					],
				)?;
			}
		}
		return Ok(());
	}
	let limit = std::env::var(LIMIT)
		.ok()
		.map(|s| s.parse::<usize>())
		.transpose()?;
	let mut limits = Limits::default();
	let root = super::is_world_root()?;
	if let Some(bytes) = limit {
		if std::env::var(NODE)? == "yes" {
			limits.node = MemoryBudget::new(bytes);
		} else if root {
			limits.rank = MemoryBudget::new(bytes);
		}
	}
	let (ranks, charge, small, after, failure, preserved, remaining) =
		run(Placement::World, limits, |job| {
			let smaller = job.state_vector(3)?;
			let small = job.view().allocated_bytes();
			smaller.release()?;
			let mut first = job.state_vector(4)?;
			first.init_plus()?;
			let charge = job.view().allocated_bytes();
			let second = job.state_vector(4);
			let after = job.view().allocated_bytes();
			let failure = match second {
				Ok(other) => {
					other.release()?;
					None
				}
				Err(error) => Some(error),
			};
			let preserved = first.amplitude(15)?;
			first.release()?;
			job.state_vector(4)?.release()?;
			Ok((
				job.ranks(),
				charge,
				small,
				after,
				failure,
				preserved,
				job.view().allocated_bytes(),
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	// Eight additional complex amplitudes, four state/workspace copies.
	verify_that!(charge.checked_sub(small), eq(512_usize.checked_div(ranks)))?;
	verify_that!(charge, gt(1024_usize.checked_div(ranks).or_fail()?))?;
	verify_that!(preserved, eq(Complex64::new(0.25, 0.)))?;
	verify_that!(remaining, eq(0))?;
	if root && limit.is_none() {
		println!("charge={charge} ");
	}
	if std::env::var("QUEST_TEST_REGISTER_FITS").as_deref() == Ok("no") {
		verify_that!(after, eq(charge))?;
		if root {
			verify_that!(
				matches!(failure, Some(Error::Budget { requested, available }) if available.checked_add(1) == Some(requested)),
				eq(true)
			)?;
		} else {
			verify_that!(
				matches!(failure, Some(Error::Rejected(e)) if e.cause() == RejectionCause::AnotherRank),
				eq(true)
			)?;
		}
	} else {
		verify_that!(failure, none())?;
		verify_that!(after, eq(charge.checked_mul(2).or_fail()?))?;
	}
	Ok(())
}

#[gtest]
fn reordered_groups_drain_forgotten_handles_on_success_and_error() -> googletest::Result<()> {
	use crate::{
		Error, MemoryBudget,
		collective::{MpiRuntime, RejectionCause},
	};
	if !supervise(
		"registers::reordered_groups_drain_forgotten_handles_on_success_and_error",
		&[4],
	)? {
		return Ok(());
	}
	// Group 0 has world ranks [2, 0]. Group 1 has ranks [3, 1].
	let placement =
		Placement::ByRank(&|rank| Some((i32::from(rank & 1 != 0), i32::from(rank < 2))));
	let limits = Limits {
		node: MemoryBudget::new(8192),
		..Limits::default()
	};
	let mut observations = None;
	let result = run(placement, limits, |job| {
		let (deployment, live) = {
			let first = job.state_vector(4)?;
			let facts = (first.deployment(), job.view().allocated_bytes());
			if job.rank() == 0 {
				// Forget on only one rank. Neither local action can be a vote.
				#[expect(clippy::forget_non_drop, reason = "exercise a forgotten job handle")]
				std::mem::forget(first);
			}
			facts
		};
		let after = job.view().allocated_bytes();
		let second = job.state_vector(4)?;
		observations = Some((job.world_rank(), job.world_ranks(), deployment, live, after));
		if job.world_rank() & 1 == 0 {
			if job.rank() == 0 {
				return Err(Error::Value("driver stopped"));
			}
			Ok(0.)
		} else {
			second.total_probability()
		}
	});
	let (world, size, deployment, live, after) = observations.or_fail()?;
	assert_rank_count(i32::try_from(size)?)?;
	verify_that!(deployment.rank(), eq(usize::from(world < 2)))?;
	verify_that!(deployment.nodes(), eq(2))?;
	verify_that!(deployment.local_amplitudes(), eq(8))?;
	verify_that!(live, gt(0))?;
	verify_that!(after, eq(live))?;
	match world {
		2 => verify_that!(
			matches!(result, Err(Error::Value("driver stopped"))),
			eq(true)
		)?,
		0 => verify_that!(
			matches!(result, Err(Error::Rejected(e)) if e.cause() == RejectionCause::AnotherRank),
			eq(true)
		)?,
		_ => verify_that!(result?, some(eq(1.)))?,
	}
	verify_that!(MpiRuntime::is_finalized(), eq(true))
}

#[gtest]
fn differing_register_selections_reject_before_reset_or_diagnostics() -> googletest::Result<()> {
	use crate::{Error, collective::RejectionCause};
	if !supervise(
		"registers::differing_register_selections_reject_before_reset_or_diagnostics",
		&[2],
	)? {
		return Ok(());
	}
	let (ranks, failures, before_reset, after_reset) =
		run(Placement::World, Limits::default(), |job| {
			let mut first = job.state_vector(4)?;
			let mut second = job.state_vector(4)?;
			first.init_plus()?;
			second.init_plus()?;
			let selected = if job.rank() == 0 {
				&mut first
			} else {
				&mut second
			};
			let failures = [
				selected.total_probability().err(),
				selected.init_zero().err(),
			];
			let before_reset = [first.amplitude(15)?, second.amplitude(15)?];
			first.init_zero()?;
			let after_reset = [first.amplitude(15)?, second.amplitude(15)?];
			Ok((job.ranks(), failures, before_reset, after_reset))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	for failure in failures {
		verify_that!(
			matches!(failure, Some(Error::Rejected(e)) if e.cause() == RejectionCause::CommonInputsDiffer),
			eq(true)
		)?;
	}
	verify_that!(before_reset, eq([Complex64::new(0.25, 0.); 2]))?;
	verify_that!(
		after_reset,
		eq([Complex64::default(), Complex64::new(0.25, 0.)])
	)
}

#[gtest]
fn charges_follow_live_registers_in_arbitrary_release_order() -> googletest::Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	if !supervise(
		"registers::charges_follow_live_registers_in_arbitrary_release_order",
		&[1],
	)? {
		return Ok(());
	}
	let (ranks, checks) = run(Placement::World, Limits::default(), |job| {
		let sample = job.state_vector(2)?;
		let charge = job.view().allocated_bytes();
		sample.release()?;
		let check = |actions: Vec<(u8, u8)>| -> googletest::Result<()> {
			// A 2-qubit register holds 4 amplitudes. Other widths vary
			// only the state and workspace, by four binary64 pairs per entry.
			let overhead = charge.checked_sub(4 * 64).or_fail()?;
			let mut live = Vec::new();
			let mut observations = Vec::new();
			let mut expected = 0_usize;
			for (width, order) in actions {
				let payload = 64_usize.checked_shl(u32::from(width)).or_fail()?;
				let bytes = overhead.checked_add(payload).or_fail()?;
				expected = expected.checked_add(bytes).or_fail()?;
				live.push((order, bytes, job.state_vector(usize::from(width))?));
				observations.push((job.view().allocated_bytes(), expected));
			}
			live.sort_by_key(|item| item.0);
			for (_, bytes, state) in live {
				state.release()?;
				expected = expected.checked_sub(bytes).or_fail()?;
				observations.push((job.view().allocated_bytes(), expected));
			}
			for (actual, model) in observations {
				verify_that!(actual, eq(model))?;
			}
			Ok(())
		};
		let mut runner = TestRunner::new_with_rng(
			Config {
				cases: 20,
				failure_persistence: None,
				..Config::default()
			},
			TestRng::deterministic_rng(RngAlgorithm::ChaCha),
		);
		let cases = proptest::collection::vec((1_u8..=8, 0_u8..=8), 1..=8);
		Ok((
			job.ranks(),
			runner.run(&cases, |actions| {
				check(actions).map_err(|e| TestCaseError::fail(e.to_string()))
			}),
		))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	checks?;
	Ok(())
}
