//! Exercise preparation through the scoped driver on real MPI ranks.
use super::{Limits, Placement, assert_rank_count, run, supervise};
use crate::{Complex64, Error, InterpreterLimits, collective::RejectionCause};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::{Invocation, invoke},
	language::vm::direct::prepared::{PreparedDispatch, prepare_dispatch},
};

pub(super) fn publication(source: Invocation) -> crate::Result<(Invocation, PreparedDispatch)> {
	let entry = source
		.verified()
		.runnable()
		.ok_or(Error::Value("missing entry"))?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())
		.map_err(|e| crate::LanguageError::Diagnostic(Box::new(source.diagnostic(&e))))?;
	Ok((source, dispatch))
}

pub(super) fn pulse(theta: f64) -> crate::Result<(Invocation, PreparedDispatch)> {
	publication(invoke! {
		gate inner(t) a { rz(pi / t) a; }
		gate outer(t) a { x a; inner(1.0) a; inner(t) a; }
		qubit[4] q;
		h q[0];
		outer(${theta}) q[1];
		output int answer = 6 * 7;
	}?)
}

#[gtest]
fn every_rank_checks_bindings_before_publishing_one_owner() -> Result<()> {
	use quest_compile::language::{classical::ValueError, vm::RuntimeCause};
	if !supervise(
		"preparation::every_rank_checks_bindings_before_publishing_one_owner",
		&[1, 2],
	)? {
		return Ok(());
	}
	let (rank, ranks, calls, refusal, charges, report, profiles, amplitude, empty) =
		run(Placement::World, Limits::default(), |job| {
			let mut state = job.state_vector(4)?;
			state.init_zero()?;
			let start = job.view().allocated_bytes();
			let mut calls = 0_usize;
			let refusal = job
				.prepare_coherent(&state, || {
					calls = calls.saturating_add(1);
					pulse(if job.rank() == 0 { 0. } else { 2. })
				})
				.err();
			let after = job.view().allocated_bytes();
			let plan = job.prepare_coherent(&state, || {
				calls = calls.saturating_add(1);
				pulse(2.)
			})?;
			let live = job.view().allocated_bytes();
			let report = plan.preparation_report();
			let profiles = plan.prepared_routine_profiles();
			let amplitude = state.amplitude(0)?;
			plan.release()?;
			let charges = [start, after, live, job.view().allocated_bytes()];
			state.release()?;
			Ok((
				job.rank(),
				job.ranks(),
				calls,
				refusal,
				charges,
				report,
				profiles,
				amplitude,
				job.view().allocated_bytes(),
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(calls, 2)?;
	if rank == 0 {
		let Some(Error::StructuredExecution(e)) = refusal else {
			return fail!("missing binding error");
		};
		verify_true!(matches!(
			e.cause,
			RuntimeCause::Value(ValueError::DivisionByZero)
		))?;
		verify_eq!((e.completed_measurements, e.completed_resets), (0, 0))?;
		verify_eq!(e.context.len(), 3)?;
		verify_true!(e.span.is_some())?;
	} else {
		verify_true!(
			matches!(refusal, Some(Error::Rejected(e)) if e.cause() == RejectionCause::AnotherRank)
		)?;
	}
	let [start, after, live, released] = charges;
	verify_eq!(after, start)?;
	verify_eq!(live.checked_sub(start), Some(report.retained_bytes))?;
	verify_gt!(report.retained_bytes, 0)?;
	verify_eq!(profiles, 2)?;
	verify_eq!(amplitude, Complex64::ONE)?;
	verify_eq!(released, start)?;
	verify_eq!(empty, 0)
}

// Build the smallest legal dispatch on one rank. Optional specialization
// changes the local resources, not the common program.
fn compiled(specialize: bool) -> crate::Result<(Invocation, PreparedDispatch)> {
	use quest_compile::language::vm::RuntimeCause;
	let source = invoke! {
		gate leaf(t) a { gphase(t); rz(tan(t)) a; }
		qubit[4] q;
		h q[0];
		negctrl @ leaf(0.25) q[1],q[3];
	}?;
	if specialize {
		return publication(source);
	}
	let entry = source
		.verified()
		.runnable()
		.ok_or(Error::Value("missing entry"))?;
	let mut low = 0_usize;
	let mut high = InterpreterLimits::default().storage_bytes;
	let prepare = |storage_bytes| {
		prepare_dispatch(
			entry,
			InterpreterLimits {
				storage_bytes,
				..InterpreterLimits::default()
			},
		)
	};
	while low < high {
		let mid = low.midpoint(high);
		match prepare(mid) {
			Ok(_) => high = mid,
			Err(e) if matches!(e.cause, RuntimeCause::StorageLimit) => {
				low = mid.checked_add(1).ok_or(Error::Overflow)?;
			}
			Err(e) => {
				return Err(
					crate::LanguageError::Diagnostic(Box::new(source.diagnostic(&e))).into(),
				);
			}
		}
	}
	let dispatch = prepare(high)
		.map_err(|e| crate::LanguageError::Diagnostic(Box::new(source.diagnostic(&e))))?;
	Ok((source, dispatch))
}

#[gtest]
fn independent_publications_agree_despite_different_libraries_and_specialization() -> Result<()> {
	use crate::preparation::GateRecipeLibrary;
	if !supervise(
		"preparation::independent_publications_agree_despite_different_libraries_and_specialization",
		&[2],
	)? {
		return Ok(());
	}
	let (rank, ranks, cold, warm, lanes, live, after, shared, empty) =
		run(Placement::World, Limits::default(), |job| {
			let state = job.state_vector(4)?;
			let mut library = GateRecipeLibrary::default();
			let first = if job.rank() == 0 {
				job.prepare_coherent_with_library(&state, &mut library, || compiled(true))?
			} else {
				job.prepare_coherent(&state, || compiled(true))?
			};
			let cold = library.len();
			let start = job.view().allocated_bytes();
			let mut lanes = 0;
			let second = job.prepare_coherent_with_library(&state, &mut library, || {
				let pair = compiled(job.rank() != 0)?;
				lanes = pair.1.fixed_gates().count();
				Ok(pair)
			})?;
			let warm = library.len();
			let live = job.view().allocated_bytes().checked_sub(start);
			let report = second.preparation_report();
			let shared = library.retained_bytes();
			second.release()?;
			let after = job.view().allocated_bytes() == start;
			state.release()?;
			first.release()?;
			Ok((
				job.rank(),
				job.ranks(),
				cold,
				warm,
				lanes,
				(live, report),
				after,
				shared,
				job.view().allocated_bytes(),
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(cold, usize::from(rank == 0))?;
	verify_eq!(warm, 1)?;
	verify_eq!(lanes, usize::from(rank != 0))?;
	verify_eq!(live.0, Some(live.1.retained_bytes))?;
	verify_eq!(live.1.shared_decompositions, lanes)?;
	verify_gt!(shared, 0)?;
	verify_true!(after)?;
	verify_eq!(empty, 0)
}

pub(super) mod agreement;

#[gtest]
fn rejected_factory_dispatch_deployment_and_effects_preserve_the_state() -> Result<()> {
	if !supervise(
		"preparation::rejected_factory_dispatch_deployment_and_effects_preserve_the_state",
		&[2],
	)? {
		return Ok(());
	}
	let (rank, ranks, before, refusals, after, empty) =
		run(Placement::World, Limits::default(), |job| {
			let mut state = job.state_vector(1)?;
			state.init_zero()?;
			let valid = || publication(invoke! { qubit q; z q; }?);
			let prior = job.prepare_coherent(&state, valid)?;
			let before = job.view().allocated_bytes();
			let mut refusals = Vec::new();
			for i in 0..7 {
				let result = job.prepare_coherent(&state, || {
					if job.rank() != 0 {
						return valid();
					}
					match i {
						0 => Err(Error::Value("construction stopped")),
						1 => Ok((valid()?.0, valid()?.1)),
						2 => publication(invoke! { qubit[2] q; z q[0]; }?),
						// Only one amplitude per rank, too few for a dense H.
						3 => publication(invoke! { qubit q; h q; }?),
						4 => publication(invoke! { qubit q; output bit m = measure q; }?),
						5 => publication(invoke! { input bool unused; qubit q; }?),
						_ => publication(invoke! { qubit q; reset q; }?),
					}
				});
				refusals.push((
					result.err(),
					job.view().allocated_bytes(),
					state.amplitude(0)?,
				));
				job.prepare_coherent(&state, valid)?.release()?;
			}
			let after = job.view().allocated_bytes();
			prior.release()?;
			state.release()?;
			Ok((
				job.rank(),
				job.ranks(),
				before,
				refusals,
				after,
				job.view().allocated_bytes(),
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(before, after)?;
	verify_eq!(empty, 0)?;
	for (i, (error, live, amplitude)) in refusals.into_iter().enumerate() {
		verify_eq!(live, before)?;
		verify_eq!(amplitude, Complex64::ONE)?;
		let error = error.or_fail()?;
		if rank == 0 {
			verify_true!(matches!(
				(i, &error),
				(0, Error::Value("construction stopped"))
					| (1, Error::Value("prepared dispatch publication mismatch"))
					| (2, Error::RegisterMismatch)
					| (
						3,
						Error::Unsupported(
							"distributed communication buffer cannot hold the gate's mixed amplitudes"
						)
					)
					| (4, Error::Unsupported("measurement"))
					| (5, Error::Unsupported("collective runtime inputs"))
					| (6, Error::Unsupported("reset"))
			))
			.with_failure_message(|| format!("case {i} reported {error}"))?;
		} else {
			verify_true!(
				matches!(error, Error::Rejected(e) if e.cause() == RejectionCause::AnotherRank)
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn shutdown_drains_interleaved_plans_and_registers_on_both_driver_outcomes() -> Result<()> {
	use crate::collective::MpiRuntime;
	if !supervise(
		"preparation::shutdown_drains_interleaved_plans_and_registers_on_both_driver_outcomes",
		&[4],
	)? {
		return Ok(());
	}
	let mut observed = None;
	let result = run(Placement::Groups { size: 2 }, Limits::default(), |job| {
		let a = job.state_vector(4)?;
		let (live, pairs) = {
			let p =
				job.prepare_coherent(&a, || publication(agreement::matrices(Complex64::I, true)?))?;
			let facts = (
				job.view().allocated_bytes(),
				p.preparation_report().matrix_pairs,
			);
			if job.rank() == 0 {
				#[expect(clippy::forget_non_drop, reason = "exercise a forgotten job handle")]
				std::mem::forget(p);
			}
			facts
		};
		let unchanged = job.view().allocated_bytes();
		let b = job.state_vector(4)?;
		let _q = job.prepare_coherent(&b, || pulse(2.))?;
		let _c = job.state_vector(4)?;
		observed = Some((job.world_rank(), job.world_ranks(), live, unchanged, pairs));
		if job.world_rank() == 0 {
			return Err(Error::Value("early exit"));
		}
		Ok(())
	});
	let (rank, ranks, live, unchanged, pairs) = observed.or_fail()?;
	verify_eq!(pairs, 1)?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(unchanged, live)?;
	verify_true!(MpiRuntime::is_finalized())?;
	match rank {
		0 => verify_true!(matches!(result, Err(Error::Value("early exit")))),
		1 => verify_true!(
			matches!(result, Err(Error::Rejected(e)) if e.cause() == RejectionCause::AnotherRank)
		),
		_ => verify_eq!(result?, Some(())),
	}
}
