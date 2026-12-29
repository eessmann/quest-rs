//! Exercise preparation through the scoped driver on real MPI ranks.
use super::{Limits, Placement, assert_rank_count, run, supervise};
use crate::{Complex64, Error, InterpreterLimits, collective::RejectionCause};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::{Invocation, invoke},
	language::vm::direct::prepared::{PreparedDispatch, prepare_dispatch},
};

fn publication(source: Invocation) -> crate::Result<(Invocation, PreparedDispatch)> {
	let entry = source
		.verified()
		.runnable()
		.ok_or(Error::Value("missing entry"))?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())
		.map_err(|e| crate::LanguageError::Diagnostic(Box::new(source.diagnostic(&e))))?;
	Ok((source, dispatch))
}

fn pulse(theta: f64) -> crate::Result<(Invocation, PreparedDispatch)> {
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
