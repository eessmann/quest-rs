use super::{Limits, Placement, run};
use googletest::prelude::*;
use quest_test_support::mpi::{MpiTest, assert_rank_count};
use std::time::Duration;

const CHILD: &str = "QUEST_SCOPED_JOB_TEST";

thread_local! {
	static EFFECT: std::cell::Cell<Option<allocation_counter::AllocationInfo>> =
		const { std::cell::Cell::new(None) };
}

// Count the entire committed walk separately from output admission.
pub(super) fn observe_effect<T>(execute: impl FnOnce() -> T) -> T {
	let mut outcome = None;
	let usage = allocation_counter::measure(|| outcome = Some(execute()));
	EFFECT.set(Some(usage));
	outcome.expect("allocation counter runs its closure")
}

// These fixtures deliberately disagree before the driver can read its rank.
fn is_world_root() -> googletest::Result<bool> {
	let rank = [
		"PMI_RANK",
		"PMIX_RANK",
		"OMPI_COMM_WORLD_RANK",
		"SLURM_PROCID",
	]
	.into_iter()
	.find_map(|key| std::env::var(key).ok())
	.or_fail()?;
	Ok(rank == "0")
}

fn supervise(name: &str, ranks: &[usize]) -> googletest::Result<bool> {
	if std::env::var(CHILD).as_deref() == Ok(name) {
		return Ok(true);
	}
	for &count in ranks {
		launch(name, count, &[])?;
	}
	Ok(false)
}

fn launch(name: &str, count: usize, options: &[(&str, &str)]) -> googletest::Result<String> {
	let mut child = MpiTest::new(count, Duration::from_secs(60))?;
	for &(key, value) in options {
		child.env(key, value);
	}
	run_child(name, count, child)
}

fn run_child(name: &str, count: usize, mut child: MpiTest) -> googletest::Result<String> {
	let path = format!("distributed::tests::{name}");
	let output = child
		.args(["--exact", &path, "--nocapture", "--test-threads=1"])
		.env(CHILD, name)
		.output()?;
	let stdout = String::from_utf8(output.stdout)?;
	verify_that!(output.status.success(), eq(true)).with_failure_message(|| {
		format!(
			"{}\n{stdout}\n{}",
			output.status,
			String::from_utf8_lossy(&output.stderr)
		)
	})?;
	verify_that!(stdout.matches("1 passed").count(), eq(count))?;
	Ok(stdout)
}

#[gtest]
fn world_runs_once_and_returns_owned_results() -> googletest::Result<()> {
	if !supervise("world_runs_once_and_returns_owned_results", &[1, 2, 4])? {
		return Ok(());
	}
	let (rank, ranks, capabilities, budget) = run(Placement::World, Limits::default(), |job| {
		Ok((
			job.rank(),
			job.ranks(),
			job.view().capabilities(),
			job.view().memory_budget(),
		))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_that!(rank, lt(ranks))?;
	verify_that!(capabilities.distributed, eq(true))?;
	verify_that!(budget.bytes(), eq(usize::MAX))?;
	verify_that!(
		run(Placement::World, Limits::default(), |_| Ok(())).is_err(),
		eq(true)
	)
}

#[gtest]
fn root_keeps_its_report_error_and_all_ranks_can_report_again() -> googletest::Result<()> {
	if !supervise(
		"root_keeps_its_report_error_and_all_ranks_can_report_again",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, failed, log) = run(Placement::World, Limits::default(), |job| {
		let mut log = String::new();
		let failed = job.report_on_root(|| {
			log.push_str("partial ");
			Err(crate::Error::RootIo(std::io::Error::other("disk full")))
		});
		job.report_on_root(|| {
			log.push_str("complete");
			Ok(())
		})?;
		Ok((job.rank(), job.ranks(), failed, log))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	if rank == 0 {
		verify_that!(
			matches!(failed, Err(crate::Error::RootIo(e)) if e.to_string() == "disk full"),
			eq(true)
		)?;
		verify_that!(log, eq("partial complete"))
	} else {
		verify_that!(
			matches!(failed, Err(crate::Error::Rejected(e)) if e.cause() == crate::collective::RejectionCause::AnotherRank),
			eq(true)
		)?;
		verify_that!(log.is_empty(), eq(true))
	}
}

#[gtest]
fn two_groups_use_independent_schedules_and_share_the_node_budget() -> googletest::Result<()> {
	if !supervise(
		"two_groups_use_independent_schedules_and_share_the_node_budget",
		&[4],
	)? {
		return Ok(());
	}
	let limits = Limits {
		rank: crate::MemoryBudget::new(8192),
		node: crate::MemoryBudget::new(4099),
	};
	let (world, size, rank, ranks, sharing, bytes, reports) =
		run(Placement::Groups { size: 2 }, limits, |job| {
			let mut reports = String::new();
			if job.world_rank() >= 2 {
				job.report_on_root(|| {
					reports.push('B');
					Ok(())
				})?;
			}
			Ok((
				job.world_rank(),
				job.world_ranks(),
				job.rank(),
				job.ranks(),
				job.ranks_on_node(),
				job.view().memory_budget().bytes(),
				reports,
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(size)?)?;
	verify_that!(ranks, eq(2))?;
	verify_that!(rank, eq(world & 1))?;
	verify_that!(reports, eq(if world == 2 { "B" } else { "" }))?;
	if std::env::var("QUEST_MPI_LAUNCHER").as_deref() != Ok("slurm") {
		verify_that!(sharing, eq(4))?;
		verify_that!(bytes, eq(1024))?;
	}
	verify_that!(bytes.checked_mul(sharing), some(le(4099)))
}

#[gtest]
fn rank_map_reorders_groups_and_excludes_idle_ranks() -> googletest::Result<()> {
	if !supervise("rank_map_reorders_groups_and_excludes_idle_ranks", &[4])? {
		return Ok(());
	}
	let assigned = std::cell::Cell::new(None);
	let placement = Placement::ByRank(&|world| {
		assigned.set(Some(world));
		match world {
			0 => Some((9, 10)),
			2 => Some((4, 0)),
			3 => Some((9, 0)),
			_ => None,
		}
	});
	let mut entered = false;
	let result = run(placement, Limits::default(), |job| {
		entered = true;
		Ok((
			job.rank(),
			job.ranks(),
			job.world_ranks(),
			job.ranks_on_node(),
		))
	})?;
	let world = assigned.get().or_fail()?;
	if world == 1 {
		verify_that!(entered, eq(false))?;
		return verify_that!(result, none());
	}
	let (rank, ranks, size, sharing) = result.or_fail()?;
	assert_rank_count(i32::try_from(size)?)?;
	verify_that!(rank, eq(usize::from(world == 0)))?;
	verify_that!(ranks, eq(if world == 2 { 1 } else { 2 }))?;
	if std::env::var("QUEST_MPI_LAUNCHER").as_deref() != Ok("slurm") {
		verify_that!(sharing, eq(3))?;
	}
	Ok(())
}

#[gtest]
fn one_driver_error_rejects_all_results_before_teardown() -> googletest::Result<()> {
	if !supervise("one_driver_error_rejects_all_results_before_teardown", &[2])? {
		return Ok(());
	}
	let mut rank = None;
	let result = run(Placement::World, Limits::default(), |job| {
		rank = Some(job.rank());
		if job.rank() == 1 {
			return Err(crate::Error::Value("local failure"));
		}
		Ok(7)
	});
	if rank.or_fail()? == 1 {
		verify_that!(
			matches!(result, Err(crate::Error::Value("local failure"))),
			eq(true)
		)
	} else {
		verify_that!(
			matches!(result, Err(crate::Error::Rejected(e)) if e.cause() == crate::collective::RejectionCause::AnotherRank),
			eq(true)
		)
	}
}

#[gtest]
fn different_valid_group_sizes_reject_before_any_driver() -> googletest::Result<()> {
	if !supervise("different_valid_group_sizes_reject_before_any_driver", &[2])? {
		return Ok(());
	}
	let size = if is_world_root()? { 1 } else { 2 };
	let mut entered = false;
	let result = run(Placement::Groups { size }, Limits::default(), |_| {
		entered = true;
		Ok(())
	});
	verify_that!(entered, eq(false))?;
	verify_that!(
		matches!(result, Err(crate::Error::Rejected(e)) if e.cause() == crate::collective::RejectionCause::CommonInputsDiffer),
		eq(true)
	)
}

#[gtest]
fn a_negative_group_on_one_rank_rejects_before_any_driver() -> googletest::Result<()> {
	if !supervise(
		"a_negative_group_on_one_rank_rejects_before_any_driver",
		&[2],
	)? {
		return Ok(());
	}
	let mut entered = false;
	let fault = std::cell::Cell::new(false);
	let result = run(
		Placement::ByRank(&|world| {
			fault.set(world == 1);
			Some((if fault.get() { -1 } else { 0 }, 0))
		}),
		Limits::default(),
		|_| {
			entered = true;
			Ok(())
		},
	);
	verify_that!(entered, eq(false))?;
	if fault.get() {
		verify_that!(matches!(result, Err(crate::Error::Value(_))), eq(true))?;
	} else {
		verify_that!(
			matches!(result, Err(crate::Error::Rejected(e)) if e.cause() == crate::collective::RejectionCause::AnotherRank),
			eq(true)
		)?;
	}
	verify_that!(
		run(Placement::World, Limits::default(), |_| Ok(())).is_err(),
		eq(true)
	)
}

#[gtest]
fn invalid_group_size_does_not_prevent_a_valid_group_from_finishing() -> googletest::Result<()> {
	if !supervise(
		"invalid_group_size_does_not_prevent_a_valid_group_from_finishing",
		&[4],
	)? {
		return Ok(());
	}
	let single = std::cell::Cell::new(false);
	let mut entered = false;
	let result = run(
		Placement::ByRank(&|world| {
			single.set(world == 3);
			Some((i32::from(single.get()), 0))
		}),
		Limits::default(),
		|job| {
			entered = true;
			job.report_on_root(|| Ok(()))?;
			Ok(job.ranks())
		},
	);
	verify_that!(entered, eq(single.get()))?;
	if single.get() {
		verify_that!(result?, some(eq(1)))
	} else {
		verify_that!(
			matches!(
				result,
				Err(crate::Error::Value(
					"QuEST communicator size must be a power of two"
				))
			),
			eq(true)
		)
	}
}

struct ReenterOnDrop<'a, 'job>(&'a super::Job<'job>);

impl Drop for ReenterOnDrop<'_, '_> {
	fn drop(&mut self) {
		if self.0.rank() != 0 {
			let _ = self.0.report_on_root(|| Ok(()));
		}
	}
}

fn injected_panic() -> ! {
	panic!("panic in the distributed driver")
}

#[gtest]
fn divergent_exit_reentry_and_panics_abort_the_job() -> googletest::Result<()> {
	const PATH: &str = "distributed::tests::divergent_exit_reentry_and_panics_abort_the_job";
	if let Ok(case) = std::env::var(CHILD) {
		// While the public communicator still has application messages, opening
		// that API on a peer must be detected before either API duplicates it.
		if case == "mixed" && is_world_root()? {
			let runtime = crate::collective::MpiRuntime::initialize()?;
			let _world = runtime.world()?;
			return fail!("expected an abort before the first job step");
		}
		if case == "map" {
			run(
				Placement::ByRank(&|_| {
					let _ = run(Placement::World, Limits::default(), |_| Ok(()));
					Some((0, 0))
				}),
				Limits::default(),
				|_| Ok(()),
			)?;
			return fail!("expected an abort inside the assignment callback");
		}
		run(Placement::World, Limits::default(), |job| {
			if case == "prepare" || case == "plan-release" {
				let state = job.state_vector(4)?;
				let first = job.prepare_coherent(&state, || {
					if case == "prepare" && job.rank() == 0 {
						job.report_on_root(|| Ok(()))?;
					}
					preparation::pulse(1.)
				})?;
				let second = job.prepare_coherent(&state, || preparation::pulse(2.))?;
				return if job.rank() == 0 {
					first.release()
				} else {
					second.release()
				};
			}
			if case == "release" || case == "finish" {
				let first = job.state_vector(4)?;
				let second = job.state_vector(4)?;
				if job.rank() == 0 {
					return first.release();
				}
				if case == "finish" {
					return Ok(());
				}
				return second.release();
			}
			if case == "drop" {
				let guard = ReenterOnDrop(job);
				job.report_on_root(move || {
					drop(guard);
					Ok(())
				})?;
				// A late drop could match this report, concealing the reentry.
				if job.rank() == 0 {
					job.report_on_root(|| Ok(()))?;
				}
				return Ok(());
			}
			if job.rank() != 0 && case == "diverge" {
				return Ok(());
			}
			job.report_on_root(|| match case.as_str() {
				"reenter" => job.report_on_root(|| Ok(())),
				"restart" => run(Placement::World, Limits::default(), |_| Ok(())).map(drop),
				"worker" => {
					let _ = std::thread::spawn(injected_panic).join();
					Ok(())
				}
				// A divergent exit must be detected before the writer can run.
				_ => injected_panic(),
			})
		})?;
		return fail!("expected an abort");
	}
	for (case, stage, cause) in [
		("prepare", "Prepare", "opened during the admission"),
		("plan-release", "ReleasePlan", "handshake mismatch"),
		("release", "ReleaseRegister", "handshake mismatch"),
		("finish", "ReleaseRegister", "handshake mismatch"),
		("drop", "ReportOnRoot", "opened during the admission"),
		("map", "SelectGroup", "job reentry"),
		("mixed", "OpenJob", "handshake mismatch"),
		("diverge", "FinishJob", "handshake mismatch"),
		("reenter", "ReportOnRoot", "opened during the admission"),
		("restart", "ReportOnRoot", "job reentry"),
		("root", "ReportOnRoot", "panic in the distributed driver"),
		(
			"worker",
			"outside any step",
			"panic in the distributed driver",
		),
	] {
		let output = MpiTest::new(2, Duration::from_secs(60))?
			.args(["--exact", PATH, "--nocapture", "--test-threads=1"])
			.env(CHILD, case)
			.output()?;
		let log = String::from_utf8_lossy(&output.stderr);
		verify_that!(output.status.timed_out, eq(false))?;
		verify_that!(output.status.success(), eq(false))?;
		verify_that!(
			log.lines()
				.any(|line| line.contains("quest: job abort on rank")
					&& line.contains(stage)
					&& line.contains(cause)),
			eq(true)
		)
		.with_failure_message(|| format!("{case}: {log}"))?;
	}
	Ok(())
}

#[test]
fn jobs_and_borrowed_jobs_cannot_cross_threads() {
	// Inference would be ambiguous if either type also supported Send.
	trait AmbiguousIfSend<M> {
		fn check() {}
	}
	type Plan = super::PreparedCoherentProgram<'static, 'static>;
	type Register = super::StateVector<'static, 'static>;
	impl<T: ?Sized> AmbiguousIfSend<()> for T {}
	struct ImplementsSend;
	impl<T: ?Sized + Send> AmbiguousIfSend<ImplementsSend> for T {}
	let _ = <Plan as AmbiguousIfSend<_>>::check;
	let _ = <&'static Plan as AmbiguousIfSend<_>>::check;
	let _ = <Register as AmbiguousIfSend<_>>::check;
	let _ = <&'static Register as AmbiguousIfSend<_>>::check;
	let _ = <super::Job<'static> as AmbiguousIfSend<_>>::check;
	let _ = <&'static super::Job<'static> as AmbiguousIfSend<_>>::check;
}

mod preparation;
mod registers;
mod replay;
