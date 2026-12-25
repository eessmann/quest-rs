use googletest::prelude::*;
use quest_compile::{
	BoundGate, Error, GateAction,
	dispatch_recipe::{
		DispatchStep, GateDecomposition, GateRecipeKey, GateRecipeLibrary, GateRecipeStorage,
		PrimitiveGate, RecipeLimits,
	},
};

#[gtest]
fn resolved_adjoint_shares_a_decomposition_under_different_controls() -> googletest::Result<()> {
	use DispatchStep::{Native, PhaseGate, ScalarPhase};

	let mut library = GateRecipeLibrary::default();
	let action = GateAction::Gate(BoundGate::U {
		theta: 0.125,
		phi: -0.5,
		lambda: 0.75,
	});
	let inverse = GateAction::Gate(BoundGate::U {
		theta: -0.125,
		phi: -0.75,
		lambda: 0.5,
	});
	let first = library
		.get_or_insert(GateRecipeKey::new(&action.adjoint())?)?
		.or_fail()?;
	let second = library
		.get_or_insert(GateRecipeKey::new(&inverse)?)?
		.or_fail()?;
	expect_true!(first.shares_storage_with(&second));
	expect_eq!(library.len(), 1);
	expect_eq!(first.with_zero_controls(2)?.native_calls(), 16);
	let direct = second.with_zero_controls(0)?;
	expect_eq!(direct.native_calls(), 4);
	expect_eq!(
		direct.steps().collect::<Vec<_>>(),
		vec![
			PhaseGate(0.5),
			Native(PrimitiveGate::Ry(-0.125)),
			PhaseGate(-0.75),
			ScalarPhase(-0.0625)
		]
	);
	Ok(())
}

#[gtest]
fn nonfinite_actions_are_rejected_before_lookup() {
	for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
		for action in [
			GateAction::GlobalPhase(value),
			GateAction::Gate(BoundGate::Rx(value)),
			GateAction::Gate(BoundGate::U {
				theta: 1.0,
				phi: 2.0,
				lambda: value,
			}),
		] {
			expect_that!(GateRecipeKey::new(&action), err(pat!(Error::NonFinite)));
		}
	}
}

#[gtest]
fn at_the_entry_limit_only_exact_actions_hit() -> googletest::Result<()> {
	use BoundGate::{Phase, S, U};
	use GateAction::{Gate, GlobalPhase};
	use std::f64::consts::FRAC_PI_2;

	let mut library = GateRecipeLibrary::new(RecipeLimits::new(100, 2, 4096)?);
	let u = |phi, lambda| {
		Gate(U {
			theta: 0.25,
			phi,
			lambda,
		})
	};
	let key = GateRecipeKey::new(&u(0.0, 0.5))?;
	let first = library.get_or_insert(key)?.or_fail()?;
	library
		.get_or_insert(GateRecipeKey::new(&Gate(S))?)?
		.or_fail()?;
	for miss in [
		u(-0.0, 0.5),
		u(0.0, 0.5_f64.next_up()),
		u(0.5, 0.0),
		u(0.0, 0.5).adjoint(),
		Gate(Phase(FRAC_PI_2)),
		GlobalPhase(FRAC_PI_2),
	] {
		expect_that!(library.get_or_insert(GateRecipeKey::new(&miss)?)?, none());
	}
	for _ in 0..128 {
		expect_true!(first.shares_storage_with(&library.get_or_insert(key)?.or_fail()?));
	}
	expect_eq!(library.len(), 2);
	Ok(())
}

#[gtest]
fn the_byte_limit_includes_index_storage_and_private_fallback_stays_separate()
-> googletest::Result<()> {
	let key = GateRecipeKey::new(&GateAction::GlobalPhase(-0.0))?;
	let mut reference = GateRecipeLibrary::default();
	let shared = reference.get_or_insert(key)?.or_fail()?;
	let bytes = reference.retained_bytes();
	expect_gt!(bytes, GateDecomposition::ALLOCATION_BYTES);

	let mut short =
		GateRecipeLibrary::new(RecipeLimits::new(100, 10, bytes.checked_sub(1).or_fail()?)?);
	expect_that!(short.get_or_insert(key)?, none());
	expect_true!(short.is_empty());
	expect_eq!(short.retained_bytes(), 0);
	expect_that!(short.storage(), none());
	let private = key.decompose()?;
	let step = private.with_zero_controls(0)?.steps().next().or_fail()?;
	expect_true!(
		matches!(step, DispatchStep::ScalarPhase(angle) if angle.to_bits() == (-0.0_f64).to_bits())
	);
	expect_false!(private.shares_storage_with(&shared));
	expect_true!(
		private
			.with_zero_controls(1)?
			.dispatches()
			.eq(shared.with_zero_controls(1)?.dispatches())
	);

	let mut exact = GateRecipeLibrary::new(RecipeLimits::new(100, 10, bytes)?);
	let first = exact.get_or_insert(key)?.or_fail()?;
	let positive = GateRecipeKey::new(&GateAction::GlobalPhase(0.0))?;
	expect_that!(exact.get_or_insert(positive)?, none());
	expect_true!(first.shares_storage_with(&exact.get_or_insert(key)?.or_fail()?));
	expect_eq!(exact.retained_bytes(), bytes);
	Ok(())
}

#[gtest]
fn exhausting_growth_work_preserves_hits_and_refuses_new_entries() -> googletest::Result<()> {
	let first = GateRecipeKey::new(&GateAction::Gate(BoundGate::H))?;
	let second = GateRecipeKey::new(&GateAction::Gate(BoundGate::X))?;
	let mut disabled = GateRecipeLibrary::new(RecipeLimits::new(0, 10, 4096)?);
	expect_that!(disabled.get_or_insert(first)?, none());
	expect_eq!(disabled.retained_bytes(), 0);

	let mut library = GateRecipeLibrary::new(RecipeLimits::new(1, 10, 4096)?);
	let saved = library.get_or_insert(first)?.or_fail()?;
	let bytes = library.retained_bytes();
	expect_that!(library.get_or_insert(second)?, none());
	expect_eq!(library.retained_bytes(), bytes);
	expect_true!(saved.shares_storage_with(&library.get_or_insert(first)?.or_fail()?));
	Ok(())
}

#[gtest]
fn earlier_handles_bind_signed_controls_after_growth_and_drop() -> googletest::Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	use quest_compile::dispatch_recipe::NativeDispatch::{Apply, ToggleZero};

	let mut library = GateRecipeLibrary::default();
	let key = GateRecipeKey::new(&GateAction::GlobalPhase(0.5).adjoint())?;
	let handle = library.get_or_insert(key)?.or_fail()?;
	for i in (0..96).rev() {
		let distinct = GateRecipeKey::new(&GateAction::GlobalPhase(f64::from(i)))?;
		library.get_or_insert(distinct)?.or_fail()?;
	}
	expect_eq!(library.len(), 97);
	expect_true!(handle.shares_storage_with(&library.get_or_insert(key)?.or_fail()?));
	drop(library);

	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&prop::collection::vec(any::<bool>(), 0..64), |signs| {
		let zeros = signs.iter().filter(|&&positive| !positive).count();
		let recipe = handle.with_zero_controls(zeros)?;
		let mut expected: Vec<_> = (0..zeros).map(ToggleZero).collect();
		expected.push(Apply(DispatchStep::ScalarPhase(-0.5)));
		expected.extend((0..zeros).rev().map(ToggleZero));
		prop_assert_eq!(recipe.native_calls(), expected.len());
		prop_assert_eq!(recipe.dispatches().collect::<Vec<_>>(), expected);
		Ok(())
	})?;
	expect_true!(matches!(
		handle.with_zero_controls(usize::MAX),
		Err(Error::Budget(_))
	));
	Ok(())
}

#[gtest]
fn storage_follows_index_growth_and_the_final_handle() -> googletest::Result<()> {
	let mut library = GateRecipeLibrary::default();
	expect_that!(library.storage(), none());
	let key = GateRecipeKey::new(&GateAction::GlobalPhase(1.))?;
	let first = library.get_or_insert(key)?.or_fail()?;
	let storage = library.storage().or_fail()?;
	let shared = GateDecomposition::ALLOCATION_BYTES;
	let metadata = GateRecipeStorage::ALLOCATION_BYTES;
	let one = metadata.checked_add(shared).or_fail()?;
	expect_eq!(
		storage.retained_bytes(),
		one.checked_add(size_of::<(GateRecipeKey, GateDecomposition)>())
			.or_fail()?
	);
	for i in 2..=12 {
		let key = GateRecipeKey::new(&GateAction::GlobalPhase(f64::from(i)))?;
		drop(library.get_or_insert(key)?.or_fail()?);
		expect_eq!(storage.retained_bytes(), library.retained_bytes());
	}
	let last = first.clone();
	drop(library);
	expect_eq!(storage.retained_bytes(), one);
	drop(first);
	expect_eq!(storage.retained_bytes(), one);
	drop(last);
	expect_eq!(storage.retained_bytes(), metadata);
	Ok(())
}
