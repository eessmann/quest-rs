use googletest::prelude::*;
#[path = "../examples/tutorials.rs"]
mod examples;

// ANCHOR: native_tutorial_tests
#[gtest]
fn executable_native_tutorials_pass_in_an_isolated_process() -> Result<()> {
	const NAME: &str = "executable_native_tutorials_pass_in_an_isolated_process";
	if std::env::var("QUEST_TUTORIAL_CHILD").as_deref() != Ok(NAME) {
		let status = std::process::Command::new(std::env::current_exe()?)
			.args(["--exact", NAME, "--nocapture", "--test-threads=1"])
			.env("QUEST_TUTORIAL_CHILD", NAME)
			.status()?;
		verify_that!(status.success(), eq(true))?;
		return Ok(());
	}
	let environment = quest::Environment::builder().build()?;
	let (zero, one) = examples::bell(&environment).or_fail()?;
	verify_that!(zero, near(0.5, 1.0e-13))?;
	verify_that!(one, near(0.5, 1.0e-13))?;
	verify_that!(
		examples::teleportation(&environment).or_fail()?,
		near(1.0, 1.0e-13)
	)?;
	verify_that!(
		examples::feedback(&environment).or_fail()?,
		near(1.0, 1.0e-13)
	)?;
	let (success, attempts) = examples::repeat_until_success(&environment).or_fail()?;
	verify_that!(success, eq(true))?;
	verify_that!(attempts, ge(1))?;
	verify_that!(attempts, le(2))?;
	verify_eq!(examples::captures_once(&environment).or_fail()?, (1, 4))?;
	verify_eq!(examples::array_arguments(&environment).or_fail()?, 6)?;
	Ok(())
}
// ANCHOR_END: native_tutorial_tests

#[cfg(feature = "workers")]
#[gtest]
fn optional_synthesis_tutorial_uses_an_explicit_worker_path() -> Result<()> {
	if let Some(path) = std::env::var_os("QUEST_TUTORIAL_WORKER") {
		verify_that!(
			examples::certified_synthesis(std::path::Path::new(&path)).or_fail()?,
			gt(0)
		)?;
		verify_eq!(
			examples::structured_certified_loop(std::path::Path::new(&path)).or_fail()?,
			1
		)?;
	}
	Ok(())
}

#[path = "../examples/prepared_reuse.rs"]
mod reuse;

#[gtest]
fn both_bindings_keep_their_phase_and_their_own_matrix_pair() -> Result<()> {
	use proptest::{
		prop_assert, prop_assert_eq,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	use quest::{
		Complex64, QubitCount, RunInputs,
		dispatch_recipe::{GateRecipeLibrary, RecipeLimits},
	};
	use std::{f64::consts::FRAC_1_SQRT_2, ops::Sub};

	let env = quest::Environment::builder().build()?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 32,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(0.01..3_f64, -3_f64..-0.01), |(a, b)| {
		let mut state = env.state_vector(QubitCount::new(1)?)?;
		let baseline = env.allocated_bytes();
		let mut library = GateRecipeLibrary::new(RecipeLimits::new(100, 2, 4096)?);
		let [first, second] = reuse::prepare_pair(&env, &mut library, a, b)?;
		let left = first.preparation_report();
		let right = second.preparation_report();
		prop_assert_eq!(library.len(), 2);
		prop_assert_eq!(
			(left.shared_decompositions, left.private_decompositions),
			(2, 0)
		);
		prop_assert_eq!(
			(right.shared_decompositions, right.private_decompositions),
			(1, 1)
		);
		prop_assert_eq!((left.matrix_pairs, right.matrix_pairs), (1, 1));
		prop_assert_eq!(
			env.allocated_bytes().checked_sub(baseline),
			left.retained_bytes.checked_add(right.retained_bytes)
		);
		drop(library);
		for (mut owner, angle) in [(second, b), (first, a)] {
			state.init_zero()?;
			owner.run(&mut state, &RunInputs::default())?;
			for (index, phase) in [(0, angle / 2.), (1, -angle / 2.)] {
				let expected = Complex64::from_polar(FRAC_1_SQRT_2, phase);
				prop_assert!(state.amplitude(index)?.sub(expected).norm() < 1e-13);
			}
		}
		prop_assert_eq!(env.allocated_bytes(), baseline);
		Ok(())
	})?;
	Ok(())
}
