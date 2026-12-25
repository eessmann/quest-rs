//! The MPI owners in `quest::collective`: runtime, communicators, environments and
//! their bootstrap and teardown steps.
#![cfg(all(feature = "mpi", quest_native_mpi))]

use googletest::prelude::*;
use quest::Error;
use quest::collective::{CollectiveEnvironment, MpiCommunicator, MpiRuntime, Operation};
use quest_test_support::mpi::{MpiTest, RunOutput};

const CASE: &str = "QUEST_COLLECTIVE_OWNERS_CASE";

fn child(name: &str) -> bool {
	std::env::var(CASE).as_deref() == Ok(name)
}

fn transcript(output: &RunOutput) -> String {
	format!(
		"{}\n{}\n{}",
		output.status,
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	)
}

fn mpi_ranks(
	name: &str,
	ranks: usize,
	body: impl FnOnce() -> googletest::Result<()>,
) -> googletest::Result<()> {
	if !MpiRuntime::is_available() {
		return Ok(());
	}
	if child(name) {
		return body();
	}
	let output = MpiTest::new(ranks, std::time::Duration::from_secs(60))?
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env(CASE, name)
		.output()
		.or_fail()?;
	verify_that!(output.status.success(), eq(true)).with_failure_message(|| transcript(&output))
}

fn committed(communicator: &MpiCommunicator<'_>) -> Result<quest::collective::Sequence, Error> {
	communicator.step(Operation::ReserveExternalBytes, &[], |step| {
		step.commit((), |(), effect| Ok(effect.sequence()))
	})
}

/// B2: building a second environment after the first is dropped is a rejection on
/// every rank, and a second `MpiRuntime::initialize` fails.
#[gtest]
fn mpi_survives_quest_drop_and_reinitialization_is_rejected() -> googletest::Result<()> {
	mpi_ranks(
		"mpi_survives_quest_drop_and_reinitialization_is_rejected",
		2,
		|| {
			let runtime = MpiRuntime::initialize()?;
			verify_that!(MpiRuntime::initialize().is_err(), eq(true))?;
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			verify_that!(runtime.thread_multiple(), eq(true))?;
			{
				let environment = CollectiveEnvironment::builder(&world).build()?;
				verify_that!(quest_sys::get_quest_env()?.is_mpi_user_owned, eq(true))?;
				let mut register = environment.state_vector(quest::QubitCount::new(1)?)?;
				register.init_zero()?;
			}
			verify_that!(quest_sys::is_quest_env_init(), eq(false))?;
			verify_that!(
				CollectiveEnvironment::builder(&world).build().err(),
				some(displays_as(contains_substring(
					"QuEST initialization may only be attempted once"
				)))
			)?;
			verify_that!(committed(&world).is_ok(), eq(true))?;
			verify_that!(runtime.is_active()?, eq(true))?;
			drop(world);
			drop(runtime);
			verify_that!(MpiRuntime::is_finalized(), eq(true))?;
			verify_that!(MpiRuntime::initialize().is_err(), eq(true))
		},
	)
}

/// B1: one rank building with a different threading setting is a rejection on
/// every rank; a matching build on the same communicator then succeeds.
#[gtest]
fn mismatched_environment_configuration_is_rejected_then_a_matching_build_succeeds()
-> googletest::Result<()> {
	mpi_ranks(
		"mismatched_environment_configuration_is_rejected_then_a_matching_build_succeeds",
		2,
		|| {
			let runtime = MpiRuntime::initialize()?;
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			let builder = CollectiveEnvironment::builder(&world);
			let builder = if world.rank() == 1 {
				builder.with_multithreading()
			} else {
				builder
			};
			verify_that!(
				builder.build().err(),
				some(displays_as(contains_substring(
					"common inputs differ between ranks"
				)))
			)?;
			verify_that!(quest_sys::is_quest_env_init(), eq(false))?;
			let environment = CollectiveEnvironment::builder(&world).build()?;
			verify_that!(environment.view().allocated_bytes(), eq(0))?;
			let mut register = environment.state_vector(quest::QubitCount::new(2)?)?;
			register.init_plus()?;
			verify_that!(register.total_probability()?, near(1.0, 1e-12))
		},
	)
}

/// C1: steps on a child communicator don't consume the parent's sequence numbers;
/// a child starts its own counter at 0.
#[gtest]
fn child_steps_do_not_consume_parent_sequence_numbers() -> googletest::Result<()> {
	mpi_ranks(
		"child_steps_do_not_consume_parent_sequence_numbers",
		4,
		|| {
			let runtime = MpiRuntime::initialize()?;
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			let duplicate = world.duplicate()?;
			let half = world.split_power_of_two(2)?;
			verify_that!(committed(&duplicate)?.get(), eq(0))?;
			verify_that!(committed(&duplicate)?.get(), eq(1))?;
			verify_that!(committed(&half)?.get(), eq(0))?;
			verify_that!(duplicate.identity().get(), eq(0))?;
			verify_that!(half.identity().get(), eq(1))?;
			verify_that!(committed(&world)?.get(), eq(2))
		},
	)
}

/// C1: `split` on one rank against `duplicate` on the others aborts the job.
#[gtest]
fn split_against_duplicate_aborts() -> googletest::Result<()> {
	let name = "split_against_duplicate_aborts";
	if !MpiRuntime::is_available() {
		return Ok(());
	}
	if child(name) {
		let runtime = MpiRuntime::initialize()?;
		let world = runtime.world()?;
		quest_test_support::mpi::assert_rank_count(world.size())?;
		if world.rank() == 0 {
			let _ = world.split(Some(0), 0);
		} else {
			let _ = world.duplicate();
		}
		return fail!("divergent communicator creation returned");
	}
	let output = MpiTest::new(2, std::time::Duration::from_secs(60))?
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env(CASE, name)
		.output()?;
	let stderr = String::from_utf8_lossy(&output.stderr);
	verify_that!(output.status.success(), eq(false))?;
	verify_that!(output.status.timed_out, eq(false))?;
	verify_that!(
		stderr
			.lines()
			.any(|line| line.starts_with("quest: job abort")
				&& line.contains("Split #0")
				&& line.contains("Duplicate #0")
				&& line.contains("handshake mismatch")),
		eq(true)
	)
	.with_failure_message(|| transcript(&output))
}

#[gtest]
fn mpi_threaded_views_exchange_across_threads() -> googletest::Result<()> {
	mpi_ranks("mpi_threaded_views_exchange_across_threads", 1, || {
		let runtime = MpiRuntime::initialize()?;
		let world = runtime.world()?;
		quest_test_support::mpi::assert_rank_count(world.size())?;
		let rank = world.rank();
		let view = world.threaded();
		std::thread::scope(|scope| -> googletest::Result<()> {
			let a = scope.spawn(move || {
				let mut received = [0; 3];
				view.send_receive(&[1, 2, 3], rank, 71, &mut received, rank, 72)?;
				Ok::<_, Error>(received)
			});
			let b = scope.spawn(move || {
				let mut received = [0; 3];
				view.send_receive(&[4, 5, 6], rank, 72, &mut received, rank, 71)?;
				Ok::<_, Error>(received)
			});
			verify_that!(
				a.join().map_err(|_| "worker panicked").or_fail()??,
				eq([4, 5, 6])
			)?;
			verify_that!(
				b.join().map_err(|_| "worker panicked").or_fail()??,
				eq([1, 2, 3])
			)?;
			Ok(())
		})?;
		let mut values = [0.0_f64; 2];
		let status = view.send_receive_typed(&[1.25_f64, -2.5], rank, 73, &mut values, rank, 73)?;
		verify_that!(values, eq([1.25, -2.5]))?;
		verify_that!(status.count, eq(2))?;
		verify_that!(status.source_rank, eq(rank))?;
		verify_that!(status.tag, eq(73))?;
		verify_that!(world.split_power_of_two(3).is_err(), eq(true))?;
		let subgroup = world.split_power_of_two(1)?;
		verify_that!(subgroup.size(), eq(1))?;
		verify_that!(subgroup.rank(), eq(0))
	})
}

#[gtest]
fn mpi_subgroups_and_excluded_ranks_preserve_contexts() -> googletest::Result<()> {
	mpi_ranks(
		"mpi_subgroups_and_excluded_ranks_preserve_contexts",
		4,
		|| {
			let runtime = MpiRuntime::initialize()?;
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			let rank = world.rank();
			verify_that!(world.size(), eq(4))?;
			// A negative color on one rank rejects the split on every rank.
			verify_that!(
				world
					.split(if rank == 3 { Some(-1) } else { Some(0) }, rank)
					.is_err(),
				eq(true)
			)?;
			verify_that!(
				world
					.split_power_of_two(if rank == 0 { 1 } else { 2 })
					.is_err(),
				eq(true)
			)?;
			let odd = world.split((rank < 3).then_some(0), rank)?;
			if let Some(comm) = &odd {
				verify_that!(comm.size(), eq(3))?;
				// An invalid size must not consume native initialization.
				verify_that!(
					CollectiveEnvironment::builder(comm).build().is_err(),
					eq(true)
				)?;
			}
			drop(odd);
			verify_that!(committed(&world).is_ok(), eq(true))?;
			let subgroup = world.split_power_of_two(2)?;
			let duplicate = subgroup.duplicate()?;
			verify_that!(duplicate.size(), eq(2))?;
			let environment = CollectiveEnvironment::builder(&subgroup).build()?;
			verify_that!(quest_sys::get_quest_env()?.num_nodes, eq(2))?;
			verify_that!(quest_sys::get_quest_env()?.rank, eq(subgroup.rank()))?;
			{
				let mut register = environment.state_vector(quest::QubitCount::new(3)?)?;
				register.init_plus()?;
				verify_that!(register.total_probability()?, near(1.0, 1e-12))?;
				let view = subgroup.threaded();
				let peer = 1_i32.checked_sub(subgroup.rank()).or_fail()?;
				std::thread::scope(|scope| -> googletest::Result<()> {
					let worker = scope.spawn(move || {
						let mut received = [0; 2];
						view.send_receive(&[9, 8], peer, 31, &mut received, peer, 31)?;
						Ok::<_, Error>(received)
					});
					// Native operations can proceed while the independent message
					// context is active; no lifecycle mutex protects application MPI.
					register.init_zero()?;
					verify_that!(
						worker.join().map_err(|_| "worker panicked").or_fail()??,
						eq([9, 8])
					)?;
					Ok(())
				})?;
			}
			drop(environment);
			verify_that!(runtime.is_active()?, eq(true))?;
			verify_that!(committed(&subgroup).is_ok(), eq(true))?;
			verify_that!(
				CollectiveEnvironment::builder(&subgroup).build().is_err(),
				eq(true)
			)
		},
	)
}

#[gtest]
fn mpi_distributed_drop_with_live_resource_aborts_job() -> googletest::Result<()> {
	let name = "mpi_distributed_drop_with_live_resource_aborts_job";
	if !MpiRuntime::is_available() {
		return Ok(());
	}
	if child(name) {
		let runtime = MpiRuntime::initialize()?;
		let world = runtime.world()?;
		quest_test_support::mpi::assert_rank_count(world.size())?;
		let rank = world.rank();
		let environment = CollectiveEnvironment::builder(&world).build()?;
		let live = quest_sys::create_qureg(3)?;
		let directory = std::path::PathBuf::from(
			std::env::var_os("QUEST_COLLECTIVE_WITNESSES")
				.ok_or_else(|| std::io::Error::other("missing fatal witness directory"))?,
		);
		quest_test_support::witness::write(
			&directory,
			&format!("live-resource-{rank}"),
			b"live register before environment drop\n",
		)?;
		verify_that!(committed(&world).is_ok(), eq(true))?;
		// The negative control permits a valid returning drop without changing QuEST.
		let release_live_resource =
			std::env::var("QUEST_COLLECTIVE_RELEASE_BEFORE_DROP").as_deref() == Ok("1");
		if release_live_resource {
			drop(live);
		}
		drop(environment);
		quest_test_support::witness::write(
			&directory,
			&format!("after-environment-drop-{rank}"),
			b"environment drop returned\n",
		)?;
		if release_live_resource {
			verify_that!(committed(&world).is_ok(), eq(true))?;
		}
		return fail!("invalid distributed destruction order returned");
	}
	let (witnesses, output) = run_drop_fixture(false)?;
	assert_live_resource_abort(witnesses.path(), &output)
}

fn run_drop_fixture(
	release_live_resource: bool,
) -> googletest::Result<(quest_test_support::witness::WitnessDirectory, RunOutput)> {
	let name = "mpi_distributed_drop_with_live_resource_aborts_job";
	let witnesses = quest_test_support::witness::WitnessDirectory::new()?;
	let output = MpiTest::new(2, std::time::Duration::from_secs(60))?
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env(CASE, name)
		.env("QUEST_COLLECTIVE_WITNESSES", witnesses.path())
		.env(
			"QUEST_COLLECTIVE_RELEASE_BEFORE_DROP",
			if release_live_resource { "1" } else { "0" },
		)
		.output()
		.or_fail()?;
	Ok((witnesses, output))
}

fn assert_live_resource_abort(
	witnesses: &std::path::Path,
	output: &RunOutput,
) -> googletest::Result<()> {
	verify_that!(output.status.success(), eq(false))?;
	verify_that!(output.status.timed_out, eq(false))?;
	for rank in 0..2 {
		verify_that!(
			std::fs::read(witnesses.join(format!("live-resource-{rank}")))?,
			eq(&b"live register before environment drop\n".to_vec())
		)?;
		verify_that!(
			witnesses
				.join(format!("after-environment-drop-{rank}"))
				.try_exists()?,
			eq(false)
		)?;
	}
	let stderr = String::from_utf8_lossy(&output.stderr);
	verify_that!(
		stderr
			.lines()
			.any(|line| line.starts_with("quest: job abort")
				&& line.contains("DropEnvironment")
				&& line.contains("failure after the commit point")),
		eq(true)
	)
	.with_failure_message(|| transcript(output))
}

#[gtest]
fn mpi_distributed_drop_return_cannot_satisfy_abort_assertions() -> googletest::Result<()> {
	if !MpiRuntime::is_available() {
		return Ok(());
	}
	let (witnesses, output) = run_drop_fixture(true)?;
	verify_that!(output.status.success(), eq(false))?;
	verify_that!(output.status.timed_out, eq(false))?;
	for rank in 0..2 {
		verify_that!(
			std::fs::read(witnesses.path().join(format!("live-resource-{rank}")))?,
			eq(&b"live register before environment drop\n".to_vec())
		)?;
		verify_that!(
			std::fs::read(
				witnesses
					.path()
					.join(format!("after-environment-drop-{rank}"))
			)?,
			eq(&b"environment drop returned\n".to_vec())
		)?;
	}
	verify_that!(
		assert_live_resource_abort(witnesses.path(), &output).is_err(),
		eq(true)
	)
}

#[gtest]
fn shared_memory_topology_survives_split_and_reports_actual_placement() -> googletest::Result<()> {
	mpi_ranks(
		"shared_memory_topology_survives_split_and_reports_actual_placement",
		4,
		|| {
			let runtime = MpiRuntime::initialize()?;
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			let topology = world.shared_memory_topology()?;
			verify_that!(
				topology.local_rank >= 0 && topology.local_rank < topology.local_size,
				eq(true)
			)?;
			verify_that!(topology.leader_rank <= world.rank(), eq(true))?;
			verify_that!(!topology.processor_name.is_empty(), eq(true))?;
			let split = world.split_power_of_two(2)?;
			let sub = split.shared_memory_topology()?;
			verify_that!(sub.local_size <= 2 && sub.local_size > 0, eq(true))?;
			verify_that!(sub.leader_rank <= split.rank(), eq(true))?;
			verify_that!(sub.processor_name, eq(&topology.processor_name))?;
			Ok(())
		},
	)
}
