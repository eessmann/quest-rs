//! The collective step on a plain `Environment`: the single-process identity adapter.
use googletest::prelude::*;
use quest::collective::{ExecutionContext, Operation};
use quest::{Environment, Error};

fn isolated(name: &str, body: impl FnOnce() -> Result<()>) -> Result<()> {
	if std::env::var("QUEST_COLLECTIVE_STEP_TEST").as_deref() == Ok(name) {
		return body();
	}
	let output = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env("QUEST_COLLECTIVE_STEP_TEST", name)
		.output()?;
	if !output.status.success() {
		return fail!(
			"child status: {}\n{}\n{}",
			output.status,
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		);
	}
	Ok(())
}

#[gtest]
fn identity_admission_failure_returns_the_ranks_own_error() -> Result<()> {
	isolated(
		"identity_admission_failure_returns_the_ranks_own_error",
		|| {
			let env = Environment::builder().build()?;
			let outcome: std::result::Result<(), Error> =
				env.step(Operation::ReserveExternalBytes, &[], |step| {
					if step.ranks() == 1 {
						return Err(Error::Value("local admission failed"));
					}
					step.commit((), |(), _| Ok(()))
				});
			verify_that!(
				matches!(outcome, Err(Error::Value("local admission failed"))),
				eq(true)
			)?;
			Ok(())
		},
	)
}

#[gtest]
fn identity_effect_failure_returns_the_error() -> Result<()> {
	isolated("identity_effect_failure_returns_the_error", || {
		let env = Environment::builder().build()?;
		let outcome: std::result::Result<(), Error> =
			env.step(Operation::ReserveExternalBytes, &[], |step| {
				step.commit((), |(), _| Err(Error::Value("native effect failed")))
			});
		verify_that!(
			matches!(outcome, Err(Error::Value("native effect failed"))),
			eq(true)
		)?;
		Ok(())
	})
}

#[gtest]
fn identity_steps_consume_one_sequence_number_each_rejected_or_committed() -> Result<()> {
	isolated(
		"identity_steps_consume_one_sequence_number_each_rejected_or_committed",
		|| {
			let env = Environment::builder().build()?;
			let committed = |env: &Environment| {
				env.step(Operation::ReserveExternalBytes, &[], |step| {
					step.commit((), |(), effect| Ok::<_, Error>(effect.sequence()))
				})
			};
			let first = committed(&env)?;
			let rejected: std::result::Result<(), Error> =
				env.step(Operation::ReserveExternalBytes, &[], |step| {
					step.agree(Err(Error::Value("no")))?;
					step.commit((), |(), _| Ok(()))
				});
			verify_that!(rejected.is_err(), eq(true))?;
			let early: std::result::Result<(), Error> =
				env.step(Operation::ReserveExternalBytes, &[], |_| {
					Err(Error::Value("early return"))
				});
			verify_that!(early.is_err(), eq(true))?;
			let last = committed(&env)?;
			verify_that!(last.get().checked_sub(first.get()), some(eq(3)))?;
			Ok(())
		},
	)
}

#[gtest]
fn identity_agreements_return_the_ranks_own_verdict_and_maximum() -> Result<()> {
	isolated(
		"identity_agreements_return_the_ranks_own_verdict_and_maximum",
		|| {
			let env = Environment::builder().build()?;
			let outcome = env.step(Operation::ReserveExternalBytes, &[], |step| {
				step.require_equal(b"common input");
				let value = step.agree(Ok::<_, Error>(7))?;
				let maximum = step.agree_max(value)?;
				let ranks = step.ranks();
				step.commit((), |(), _| Ok::<_, Error>((ranks, maximum)))
			})?;
			verify_that!(outcome, eq((1, 7)))?;
			Ok(())
		},
	)
}

/// One rank has nothing to compare, so a costly encoding is never made.
#[gtest]
fn identity_step_never_encodes_a_streamed_common_input() -> Result<()> {
	isolated(
		"identity_step_never_encodes_a_streamed_common_input",
		|| {
			let env = Environment::builder().build()?;
			let mut encoded = false;
			let outcome: std::result::Result<(), Error> =
				env.step(Operation::ReserveExternalBytes, &[], |step| {
					step.require_equal_with(|sink| {
						encoded = true;
						sink.write_bytes(b"common input");
					});
					step.commit((), |(), _| Ok(()))
				});
			outcome?;
			verify_that!(encoded, eq(false))
		},
	)
}

/// The child opens a step during another step's admission; the parent checks it aborted.
#[gtest]
fn identity_step_opened_during_admission_aborts() -> Result<()> {
	const NAME: &str = "identity_step_opened_during_admission_aborts";
	if std::env::var("QUEST_COLLECTIVE_STEP_TEST").as_deref() == Ok(NAME) {
		let env = Environment::builder().build()?;
		let _: std::result::Result<(), Error> =
			env.step(Operation::ReserveExternalBytes, &[], |outer| {
				let _: std::result::Result<(), Error> =
					env.step(Operation::StateVector, &[], |inner| {
						inner.commit((), |(), _| Ok(()))
					});
				outer.commit((), |(), _| Ok(()))
			});
		return fail!("a step opened during admission returned");
	}
	let output = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", NAME, "--nocapture", "--test-threads=1"])
		.env("QUEST_COLLECTIVE_STEP_TEST", NAME)
		.output()?;
	let stderr = String::from_utf8_lossy(&output.stderr);
	verify_that!(output.status.success(), eq(false))?;
	verify_that!(output.status.code(), none())?;
	verify_that!(
		stderr
			.lines()
			.filter(|l| l.starts_with("quest: job abort"))
			.count(),
		eq(1)
	)?;
	verify_that!(
		stderr.as_ref(),
		contains_substring(
			"quest: job abort on rank 0 in StateVector #1: a step was opened during the admission of ReserveExternalBytes #0"
		)
	)?;
	Ok(())
}
