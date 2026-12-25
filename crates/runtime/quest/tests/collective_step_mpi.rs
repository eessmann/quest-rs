//! The collective step's contract over MPI, observed on every rank: the `Result`
//! each rank returns, the exit status, the abort log line, and the absence of a
//! timeout. Faults are injected through the step's own closures, so these tests run
//! the release protocol.
#![cfg(all(feature = "mpi", quest_native_mpi))]
use googletest::prelude::*;
use quest::Error;
use quest::collective::{MpiCommunicator, MpiRuntime, Operation, Rejection, RejectionCause};
use quest_test_support::{
	mpi::{MpiTest, RunOutput},
	witness::{self, WitnessDirectory},
};
use std::{io::Read as _, path::PathBuf, thread, time::Duration};

const CASE: &str = "QUEST_COLLECTIVE_STEP_MPI_CASE";
const WITNESSES: &str = "QUEST_COLLECTIVE_STEP_MPI_WITNESSES";

fn child(name: &str) -> bool {
	std::env::var(CASE).as_deref() == Ok(name)
}

fn launch(name: &str, ranks: usize) -> googletest::Result<RunOutput> {
	Ok(MpiTest::new(ranks, Duration::from_secs(60))?
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env(CASE, name)
		.output()?)
}

/// Run `body` on `ranks` ranks of a fresh world communicator; every rank must succeed.
fn on_ranks(
	name: &str,
	ranks: usize,
	body: impl FnOnce(&MpiRuntime, &MpiCommunicator<'_>) -> googletest::Result<()>,
) -> googletest::Result<()> {
	if child(name) {
		let runtime = MpiRuntime::initialize()?;
		let world = runtime.world()?;
		quest_test_support::mpi::assert_rank_count(world.size())?;
		return body(&runtime, &world);
	}
	let output = launch(name, ranks)?;
	verify_that!(output.status.success(), eq(true)).with_failure_message(|| transcript(&output))
}

fn transcript(output: &RunOutput) -> String {
	format!(
		"{}\n{}\n{}",
		output.status,
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	)
}

/// The job ended by `MPI_Abort`: non-zero exit, no timeout, and every rank that
/// logged an abort logged exactly one line, naming `operation` and `cause`.
fn verify_aborted(output: &RunOutput, operation: &str, cause: &str) -> googletest::Result<()> {
	let stderr = String::from_utf8_lossy(&output.stderr);
	let lines: Vec<&str> = stderr
		.lines()
		.filter(|line| line.starts_with("quest: job abort"))
		.collect();
	verify_that!(output.status.success(), eq(false)).with_failure_message(|| transcript(output))?;
	verify_that!(output.status.timed_out, eq(false)).with_failure_message(|| transcript(output))?;
	verify_that!(lines.is_empty(), eq(false)).with_failure_message(|| transcript(output))?;
	for rank in 0..8 {
		let prefix = format!("quest: job abort on rank {rank} ");
		verify_that!(
			lines
				.iter()
				.filter(|line| line.starts_with(&prefix))
				.count()
				<= 1,
			eq(true)
		)
		.with_failure_message(|| transcript(output))?;
	}
	verify_that!(
		lines
			.iter()
			.any(|line| line.contains(operation) && line.contains(cause)),
		eq(true)
	)
	.with_failure_message(|| transcript(output))
}

/// Run an aborting fixture: the child must never return normally.
fn aborts(
	name: &str,
	ranks: usize,
	body: impl FnOnce(&MpiRuntime, &MpiCommunicator<'_>) -> googletest::Result<()>,
) -> googletest::Result<Option<RunOutput>> {
	if child(name) {
		let runtime = MpiRuntime::initialize()?;
		let world = runtime.world()?;
		quest_test_support::mpi::assert_rank_count(world.size())?;
		body(&runtime, &world)?;
		return fail!("the fixture returned instead of aborting the job").map(|()| None);
	}
	Ok(Some(launch(name, ranks)?))
}

fn committed(world: &MpiCommunicator<'_>) -> std::result::Result<(), Error> {
	world.step(Operation::ReserveExternalBytes, &[], |step| {
		step.commit((), |(), _| Ok(()))
	})
}

fn rejected_by_another_rank(error: &Error, operation: Operation) -> bool {
	matches!(error, Error::Rejected(rejection)
		if rejection.cause() == RejectionCause::AnotherRank && rejection.operation() == operation)
}

/// P1: any one rank's admission failure rejects on every rank; that rank keeps its cause.
/// P10: the next step on the same communicator then succeeds.
#[gtest]
fn one_ranks_admission_failure_rejects_on_every_rank_and_the_next_step_succeeds()
-> googletest::Result<()> {
	on_ranks(
		"one_ranks_admission_failure_rejects_on_every_rank_and_the_next_step_succeeds",
		4,
		|_, world| {
			let outcome: std::result::Result<(), Error> =
				world.step(Operation::ReserveExternalBytes, &[], |step| {
					if step.rank() == 2 {
						return Err(Error::Value("rank two cannot admit"));
					}
					step.commit((), |(), _| Ok(()))
				});
			let error = outcome.err().or_fail()?;
			if world.rank() == 2 {
				verify_that!(
					matches!(error, Error::Value("rank two cannot admit")),
					eq(true)
				)?;
			} else {
				verify_that!(
					rejected_by_another_rank(&error, Operation::ReserveExternalBytes),
					eq(true)
				)?;
			}
			verify_that!(committed(world).is_ok(), eq(true))
		},
	)
}

/// P2, issue #2's regression test: an early `?` between two agreements is this
/// rank's "no" vote in the agreement its peers are waiting in.
#[gtest]
fn early_return_between_agreements_is_a_rejection() -> googletest::Result<()> {
	on_ranks(
		"early_return_between_agreements_is_a_rejection",
		2,
		|_, world| {
			let local = |rank: i32| {
				if rank == 1 {
					Err(Error::Value(
						"a fallible call failed after the first agreement",
					))
				} else {
					Ok(())
				}
			};
			let outcome: std::result::Result<(), Error> =
				world.step(Operation::StateVector, &[], |step| {
					step.agree(Ok::<_, Error>(()))?;
					local(world.rank())?;
					step.agree(Ok::<_, Error>(()))?;
					step.commit((), |(), _| Ok(()))
				});
			let error = outcome.err().or_fail()?;
			if world.rank() == 1 {
				verify_that!(
					matches!(
						error,
						Error::Value("a fallible call failed after the first agreement")
					),
					eq(true)
				)?;
			} else {
				verify_that!(
					rejected_by_another_rank(&error, Operation::StateVector),
					eq(true)
				)?;
			}
			verify_that!(committed(world).is_ok(), eq(true))
		},
	)
}

/// P3: a handshake mismatch in the operation aborts the job.
#[gtest]
fn operation_mismatch_at_the_handshake_aborts() -> googletest::Result<()> {
	let name = "operation_mismatch_at_the_handshake_aborts";
	let Some(output) = aborts(name, 2, |_, world| {
		let operation = if world.rank() == 0 {
			Operation::StateVector
		} else {
			Operation::Project
		};
		let _: std::result::Result<(), Error> =
			world.step(operation, &[], |step| step.commit((), |(), _| Ok(())));
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(&output, "StateVector", "handshake mismatch")?;
	verify_aborted(&output, "Project", "handshake mismatch")
}

/// P3: a handshake mismatch in the resources a step touches aborts the job.
#[gtest]
fn resource_mismatch_at_the_handshake_aborts() -> googletest::Result<()> {
	let name = "resource_mismatch_at_the_handshake_aborts";
	let Some(output) = aborts(name, 2, |_, world| {
		let first = world.duplicate()?;
		let second = world.duplicate()?;
		verify_that!(first.identity() == second.identity(), eq(false))?;
		let touched = if world.rank() == 0 {
			first.identity()
		} else {
			second.identity()
		};
		let _: std::result::Result<(), Error> =
			world.step(Operation::Project, &[touched], |step| {
				step.commit((), |(), _| Ok(()))
			});
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(&output, "Project #2", "handshake mismatch")
}

/// P4: an `Err` after the commit point aborts the job.
#[gtest]
fn failure_after_the_commit_point_aborts() -> googletest::Result<()> {
	let name = "failure_after_the_commit_point_aborts";
	let Some(output) = aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Project, &[], |step| {
			step.commit((), |(), _| {
				if rank == 0 {
					Err(Error::Value("the native effect failed"))
				} else {
					Ok(())
				}
			})
		});
		committed(world)?;
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"rank 0 in Project #0",
		"failure after the commit point: invalid value: the native effect failed",
	)
}

/// Give this rank a stderr pipe whose reader is late, or never reads at all. A late
/// reader leaves its witness just before it takes the log line.
fn read_stderr_late(delay: Option<Duration>) -> std::io::Result<()> {
	let witnesses = std::env::var_os(WITNESSES).map(PathBuf::from);
	let (mut reader, writer) = std::io::pipe()?;
	rustix::stdio::dup2_stderr(&writer)?;
	thread::spawn(move || {
		let Some((delay, witnesses)) = delay.zip(witnesses) else {
			loop {
				thread::park();
			}
		};
		thread::sleep(delay);
		witness::write(&witnesses, "unread-line", b"the abort is waiting\n")?;
		reader.read(&mut [0_u8; 4096])
	});
	Ok(())
}

/// Rank 1 fails after the commit point while its stderr has a late reader.
fn late_reader_fixture(
	name: &str,
	delay: Option<Duration>,
) -> googletest::Result<Option<(WitnessDirectory, RunOutput)>> {
	if !child(name) {
		let witnesses = WitnessDirectory::new()?;
		let output = MpiTest::new(2, Duration::from_secs(60))?
			.args(["--exact", name, "--nocapture", "--test-threads=1"])
			.env(CASE, name)
			.env(WITNESSES, witnesses.path())
			.output()?;
		verify_that!(output.status.success(), eq(false))
			.with_failure_message(|| transcript(&output))?;
		verify_that!(output.status.timed_out, eq(false))
			.with_failure_message(|| transcript(&output))?;
		return Ok(Some((witnesses, output)));
	}
	aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Project, &[], |step| {
			step.commit((), |(), _| {
				if rank == 1 {
					read_stderr_late(delay).map_err(|_| Error::Value("no stderr pipe"))?;
					return Err(Error::Value("the native effect failed"));
				}
				Ok(())
			})
		});
		committed(world)?;
		Ok(())
	})
	.map(|_| None)
}

/// ADR-0003: the abort request must not overtake the log line. MPICH's launcher reads
/// the two on separate channels and drops the line when the request comes first.
#[gtest]
fn abort_waits_until_its_log_line_is_read() -> googletest::Result<()> {
	let name = "abort_waits_until_its_log_line_is_read";
	let Some((witnesses, output)) = late_reader_fixture(name, Some(Duration::from_millis(200)))?
	else {
		return Ok(());
	};
	verify_that!(witnesses.path().join("unread-line").exists(), eq(true))
		.with_failure_message(|| transcript(&output))
}

/// ADR-0003: a reader that never takes the log line cannot hold up the abort.
#[gtest]
fn abort_does_not_wait_for_a_stalled_reader() -> googletest::Result<()> {
	late_reader_fixture("abort_does_not_wait_for_a_stalled_reader", None).map(|_| ())
}

#[expect(
	clippy::panic,
	reason = "P5 injects a panic through the step's own closures"
)]
fn panic_here(place: &str) {
	panic!("injected panic {place}");
}

fn panic_fixture(name: &str, place: &'static str) -> googletest::Result<Option<RunOutput>> {
	aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Run, &[], |step| {
			if rank == 1 && place == "during admission" {
				panic_here(place);
			}
			step.commit((), |(), _| {
				if rank == 1 && place == "during the native effect" {
					panic_here(place);
				}
				Ok(())
			})
		});
		if rank == 1 && place == "between steps" {
			panic_here(place);
		}
		committed(world)?;
		committed(world)?;
		Ok(())
	})
}

/// P5: a panic during admission aborts the job. Tested under unwinding: std runs the
/// panic hook before the panic runtime, so `panic = "abort"` builds take the same path.
#[gtest]
fn panic_during_admission_aborts() -> googletest::Result<()> {
	let Some(output) = panic_fixture("panic_during_admission_aborts", "during admission")? else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"rank 1 in Run #0",
		"injected panic during admission",
	)
}

/// P5: a panic during the native effect aborts the job.
#[gtest]
fn panic_during_the_native_effect_aborts() -> googletest::Result<()> {
	let Some(output) = panic_fixture(
		"panic_during_the_native_effect_aborts",
		"during the native effect",
	)?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"rank 1 in Run #0",
		"injected panic during the native effect",
	)
}

/// P5: a panic between steps aborts the job.
#[gtest]
fn panic_between_steps_aborts() -> googletest::Result<()> {
	let Some(output) = panic_fixture("panic_between_steps_aborts", "between steps")? else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"rank 1 outside any step",
		"injected panic between steps",
	)
}

/// P5: threads of one rank that panic together log one line between them.
#[gtest]
fn threads_that_panic_together_log_one_line() -> googletest::Result<()> {
	const THREADS: usize = 8;
	let name = "threads_that_panic_together_log_one_line";
	let Some(output) = aborts(name, 1, |_, _| {
		let together = std::sync::Barrier::new(THREADS);
		thread::scope(|scope| {
			for _ in 0..THREADS {
				scope.spawn(|| {
					together.wait();
					panic_here("on every thread");
				});
			}
		});
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"rank 0 outside any step",
		"injected panic on every thread",
	)
}

/// P6: a failure inside an exchange aborts the job.
#[gtest]
fn failure_inside_an_exchange_aborts() -> googletest::Result<()> {
	let name = "failure_inside_an_exchange_aborts";
	let Some(output) = aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Run, &[], |step| {
			step.exchange(|lane| {
				if rank == 0 {
					return Err(Error::Value("routing failed mid-exchange"));
				}
				let mut received = [0_u8; 1];
				lane.receive_bytes(&mut received, 0, 5)?;
				Ok(())
			})?;
			step.commit((), |(), _| Ok(()))
		});
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"rank 0 in Run #0",
		"failure inside an exchange: invalid value: routing failed mid-exchange",
	)
}

/// P6: once an exchange has returned, a later failure is a rejection.
#[gtest]
fn failure_after_an_exchange_returns_is_a_rejection() -> googletest::Result<()> {
	on_ranks(
		"failure_after_an_exchange_returns_is_a_rejection",
		2,
		|_, world| {
			let rank = world.rank();
			let outcome: std::result::Result<u8, Error> = world.step(Operation::Run, &[], |step| {
				let received = step.exchange(|lane| {
					let mut received = [0_u8; 1];
					lane.send_receive_bytes(&[u8::from(rank == 0)], rank ^ 1, 9, &mut received)?;
					let [byte] = received;
					Ok::<_, Error>(byte)
				})?;
				if rank == 1 {
					return Err(Error::Value("admission failed after the exchange"));
				}
				step.commit(received, |received, _| Ok(received))
			});
			let error = outcome.err().or_fail()?;
			if rank == 1 {
				verify_that!(
					matches!(error, Error::Value("admission failed after the exchange")),
					eq(true)
				)?;
			} else {
				verify_that!(rejected_by_another_rank(&error, Operation::Run), eq(true))?;
			}
			verify_that!(committed(world).is_ok(), eq(true))
		},
	)
}

/// P7: a nested step rejected inside a native effect aborts the job.
#[gtest]
fn nested_step_rejected_inside_a_native_effect_aborts() -> googletest::Result<()> {
	let name = "nested_step_rejected_inside_a_native_effect_aborts";
	let Some(output) = aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Run, &[], |step| {
			step.commit((), |(), _| {
				world.step(Operation::Project, &[], |nested| {
					if rank == 1 {
						return Err(Error::Value("nested admission failed"));
					}
					nested.commit((), |(), _| Ok(()))
				})
			})
		});
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"Project #1",
		"a step nested in a native effect was rejected",
	)
}

fn teardown_fixture(name: &str, environment: bool) -> googletest::Result<Option<RunOutput>> {
	aborts(name, 2, |_, world| {
		let rank = world.rank();
		if environment {
			let environment = quest::collective::CollectiveEnvironment::builder(world).build()?;
			if rank == 0 {
				drop(environment);
			} else {
				let _ = environment.state_vector(quest::QubitCount::new(2)?);
			}
		} else {
			let duplicate = world.duplicate()?;
			if rank == 0 {
				drop(duplicate);
			} else {
				let _ = committed(&duplicate);
			}
		}
		Ok(())
	})
}

/// P8: one rank dropping its environment while its peers open a step aborts.
#[gtest]
fn dropping_an_environment_early_aborts() -> googletest::Result<()> {
	let Some(output) = teardown_fixture("dropping_an_environment_early_aborts", true)? else {
		return Ok(());
	};
	verify_aborted(&output, "DropEnvironment", "handshake mismatch")
}

/// P8: one rank dropping a communicator while its peers open a step on it aborts.
#[gtest]
fn dropping_a_communicator_early_aborts() -> googletest::Result<()> {
	let Some(output) = teardown_fixture("dropping_a_communicator_early_aborts", false)? else {
		return Ok(());
	};
	verify_aborted(&output, "DropCommunicator", "handshake mismatch")
}

/// P8: one rank dropping its runtime while its peers open a step on it aborts.
#[gtest]
fn dropping_the_runtime_early_aborts() -> googletest::Result<()> {
	let name = "dropping_the_runtime_early_aborts";
	if child(name) {
		let runtime = MpiRuntime::initialize()?;
		let rank = {
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			world.rank()
		};
		if rank == 0 {
			drop(runtime);
		} else {
			let _ = runtime.world();
		}
		return fail!("the fixture returned instead of aborting the job");
	}
	let output = launch(name, 2)?;
	verify_aborted(&output, "DropRuntime", "handshake mismatch")
}

/// P9: unequal common inputs are a rejection on every rank, not an abort.
#[gtest]
fn unequal_common_inputs_are_a_rejection() -> googletest::Result<()> {
	on_ranks("unequal_common_inputs_are_a_rejection", 2, |_, world| {
		let rank = world.rank();
		let outcome: std::result::Result<(), Error> =
			world.step(Operation::Probability, &[], |step| {
				step.require_equal(&rank.to_le_bytes());
				step.commit((), |(), _| Ok(()))
			});
		verify_that!(
			matches!(outcome, Err(Error::Rejected(rejection))
				if rejection.cause() == RejectionCause::CommonInputsDiffer),
			eq(true)
		)?;
		let streamed: std::result::Result<(), Error> =
			world.step(Operation::Probability, &[], |step| {
				step.require_equal_with(|sink| sink.write_bytes(b"identical on every rank"));
				step.commit((), |(), _| Ok(()))
			});
		verify_that!(streamed.is_ok(), eq(true))
	})
}

/// P11: a rank that takes a different number of phases aborts the job.
#[gtest]
fn different_phase_counts_abort() -> googletest::Result<()> {
	let name = "different_phase_counts_abort";
	let Some(output) = aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Prepare, &[], |step| {
			if rank == 0 {
				step.agree_max(1)?;
			}
			step.commit((), |(), _| Ok(()))
		});
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"Prepare #0",
		"phase structure differs between ranks",
	)
}

/// P12: opening a step during another step's admission aborts the job.
#[gtest]
fn step_opened_during_admission_aborts() -> googletest::Result<()> {
	let name = "step_opened_during_admission_aborts";
	let Some(output) = aborts(name, 2, |_, world| {
		let _: std::result::Result<(), Error> = world.step(Operation::Prepare, &[], |outer| {
			committed(world)?;
			outer.commit((), |(), _| Ok(()))
		});
		Ok(())
	})?
	else {
		return Ok(());
	};
	verify_aborted(
		&output,
		"ReserveExternalBytes #1",
		"a step was opened during the admission of Prepare #0",
	)
}

fn broadcast_fixture(name: &str, mismatch: &'static str) -> googletest::Result<Option<RunOutput>> {
	aborts(name, 2, |_, world| {
		let rank = world.rank();
		let _: std::result::Result<(), Error> = world.step(Operation::Run, &[], |step| {
			step.exchange(|lane| {
				let mut bytes = [0_u8; 4];
				let (root, length) = match (mismatch, rank) {
					("root", 1) => (1, 4),
					("length", 1) => (0, 3),
					_ => (0, 4),
				};
				lane.broadcast_bytes(root, bytes.get_mut(..length).ok_or(Error::Overflow)?);
				Ok::<_, Error>(())
			})?;
			step.commit((), |(), _| Ok(()))
		});
		Ok(())
	})
}

/// L1: a lane broadcast with a mismatched root aborts the job.
#[gtest]
fn lane_broadcast_with_mismatched_root_aborts() -> googletest::Result<()> {
	let Some(output) = broadcast_fixture("lane_broadcast_with_mismatched_root_aborts", "root")?
	else {
		return Ok(());
	};
	verify_aborted(&output, "Run #0", "lane broadcast mismatch")
}

/// L1: a lane broadcast with a mismatched length aborts the job.
#[gtest]
fn lane_broadcast_with_mismatched_length_aborts() -> googletest::Result<()> {
	let Some(output) = broadcast_fixture("lane_broadcast_with_mismatched_length_aborts", "length")?
	else {
		return Ok(());
	};
	verify_aborted(&output, "Run #0", "lane broadcast mismatch")
}

/// A rejection is a value every call site's error type can absorb.
#[gtest]
fn rejections_report_their_operation_and_sequence() -> googletest::Result<()> {
	on_ranks(
		"rejections_report_their_operation_and_sequence",
		2,
		|_, world| {
			let rank = world.rank();
			let outcome: std::result::Result<(), Rejection> =
				world.step(Operation::StateVector, &[], |step| {
					step.require_equal(&[u8::from(rank == 0)]);
					step.commit((), |(), _| Ok(()))
				});
			let rejection = outcome.err().or_fail()?;
			verify_that!(rejection.sequence().get(), eq(0))?;
			verify_that!(
				rejection.to_string(),
				eq("StateVector step #0 was rejected: common inputs differ between ranks")
			)
		},
	)
}
