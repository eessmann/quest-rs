use super::*;

#[gtest]
fn repeated_signed_powers_match_the_integer_product_after_reuse() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let original = compile(
		"gate spin a { s a; } input int n; input int i; int p=n; qubit[2] q; pow(p+1) @ pow(-2) @ pow(p+1) @ pow(p+1) @ spin q[i]; pow(p+1) @ pow(-2) @ pow(p+1) @ pow(p+1) @ s q[i];",
	)?;
	let (optimized, report) = original.optimize_classical(OptimizationLimits::default())?;
	verify_gt!(report.common_expressions_removed, 0)?;
	let check = |(n, i): (i128, i128)| -> Result<()> {
		let mut inputs = RunInputs::default();
		inputs.insert("n", integer(n)?)?;
		inputs.insert("i", integer(i)?)?;
		let p = n.checked_add(1).or_fail()?;
		let product = [p, -2, p, p]
			.into_iter()
			.try_fold(1i128, i128::checked_mul)
			.or_fail()?;
		let expected = Gate {
			kind: GateKind::S,
			parameters: vec![],
			targets: vec![usize::try_from(i.rem_euclid(2))?],
			controls: vec![],
			inverse: product < 0,
		};
		let count = usize::try_from(product.unsigned_abs())?
			.checked_mul(2)
			.or_fail()?;
		let (before, steps) = observe(&original, &inputs)?;
		verify_eq!(before, vec![expected; count])?;
		let (after, used) = observe(&optimized, &inputs)?;
		verify_eq!(after, before)?;
		verify_eq!(
			steps,
			used.checked_add(report.common_expressions_removed)
				.and_then(|n| n.checked_add(report.dead_instructions_removed))
				.or_fail()?
		)?;
		let (bound, _) = original.specialize(&inputs, true, CompileLimits::default())?;
		let (folded, _) = bound.optimize_classical(OptimizationLimits::default())?;
		verify_eq!(observe(&folded, &RunInputs::default())?.0, before)
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 32,
			failure_persistence: None,
			..Default::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(-3_i128..=2, -2_i128..=1), |case| {
		check(case).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn intervening_zero_keeps_signed_overflow_before_dynamic_bounds() -> Result<()> {
	let max = i128::from(i64::MAX);
	for (text, overflow) in [
		(
			"input int n; input int i; qubit q; pow(n) @ pow(n) @ pow(n) @ pow(0) @ x q[i];",
			true,
		),
		(
			"input int n; input int i; qubit q; pow(n) @ pow(0) @ pow(n) @ pow(n) @ x q[i];",
			false,
		),
	] {
		let original = compile(text)?;
		let mut inputs = RunInputs::default();
		inputs.insert("n", integer(max)?)?;
		let (partial, _) = original.specialize(&inputs, false, CompileLimits::default())?;
		let mut index = RunInputs::default();
		inputs.insert("i", integer(1)?)?;
		index.insert("i", integer(1)?)?;
		let (full, _) = partial.specialize(&index, true, CompileLimits::default())?;
		let mut site = None;
		for (caller, run) in [
			(&original, &inputs),
			(&partial, &index),
			(&full, &RunInputs::default()),
		] {
			let (optimized, _) = caller.optimize_classical(OptimizationLimits::default())?;
			for invocation in [caller, &optimized] {
				let span = check_failure(invocation, run, 128, |cause| {
					matches!(
						(overflow, cause),
						(true, RuntimeCause::StepLimit)
							| (
								false,
								RuntimeCause::Value(ValueError::Index {
									index: 1,
									length: 1
								})
							)
					)
				})?;
				verify_eq!(*site.get_or_insert(span), span)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn zero_count_keeps_collision_checks_and_bounds_before_alias() -> Result<()> {
	let original = compile(
		"gate unused a { x a; }
	gate child a,b { cx a,b; }
	gate collide(t) a { pow(0) @ child a[int(t)],a[int(t)-1]; }
	input float theta; qubit q; if (theta <= 0.0) { pow(0) @ collide(theta) q; }",
	)?;
	for value in [0., -1.] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"theta",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, value)?),
		)?;
		let (bound, _) = original.specialize(&inputs, true, CompileLimits::default())?;
		let (optimized, report) = bound.optimize_classical(OptimizationLimits::default())?;
		verify_eq!(report.branches_simplified, 1)?;
		let mut site = None;
		for (invocation, run) in [
			(&original, &inputs),
			(&bound, &RunInputs::default()),
			(&optimized, &RunInputs::default()),
		] {
			let span = check_failure(invocation, run, 128, |cause| {
				matches!(
					(value < 0., cause),
					(false, RuntimeCause::Alias)
						| (
							true,
							RuntimeCause::Value(ValueError::Index {
								index: -2,
								length: 1
							})
						)
				)
			})?;
			verify_eq!(*site.get_or_insert(span), span)?;
		}
	}
	Ok(())
}
