use super::*;

#[gtest]
fn a_rejected_private_gate_leaves_the_previous_hit_usable() -> googletest::Result<()> {
	let action = GateAction::GlobalPhase(0.25);
	let mut probe = Requests::new(&inputs(usize::MAX), 1)?;
	probe.gate(&action)?;
	let peak = probe.charged()?;
	let mut requests = Requests::new(&inputs(peak), 1)?;
	let first = requests.gate(&action)?;
	expect_true!(matches!(
		requests.gate(&action.adjoint()),
		Err(Error::Budget { .. })
	));
	let repeated = requests.gate(&action)?;
	expect_true!(first.shares_storage_with(&repeated));
	let report = requests.admit()?.preparation_report();
	expect_eq!(report.static_gates, 2);
	expect_eq!(report.private_decompositions, 1);
	expect_eq!(report.retained_bytes, GateDecomposition::ALLOCATION_BYTES);
	Ok(())
}

#[gtest]
fn gate_hits_charge_one_private_fallback_per_exact_action() -> googletest::Result<()> {
	use quest_compile::dispatch_recipe::RecipeLimits;
	let angles = proptest::sample::select(vec![0.0, -0.0, 0.25, -0.25, 0.25_f64.next_up()]);
	check_random_walks(angles, |angles, use_library| {
		let mut library = GateRecipeLibrary::new(RecipeLimits::new(100, 2, 4096).map_err(fail)?);
		let mut requests = Requests::new(&inputs(usize::MAX), 1)
			.map_err(fail)?
			.with_library(use_library.then_some(&mut library));
		let mut seen = BTreeMap::new();
		for &angle in &angles {
			let handle = requests
				.gate(&GateAction::GlobalPhase(angle))
				.map_err(fail)?;
			let first = seen
				.entry(angle.to_bits())
				.or_insert_with(|| handle.clone());
			proptest::prop_assert!(handle.shares_storage_with(first));
		}
		let admitted = requests.admit().map_err(fail)?;
		let report = admitted.preparation_report();
		let shared = if use_library { seen.len().min(2) } else { 0 };
		let private = seen.len().saturating_sub(shared);
		proptest::prop_assert_eq!(report.static_gates, angles.len());
		proptest::prop_assert_eq!(library.len(), shared);
		proptest::prop_assert_eq!(report.shared_decompositions, shared);
		proptest::prop_assert_eq!(report.private_decompositions, private);
		// The ledger only holds references in the caller's operand slots.
		// The temporary lookup must be gone from the retained charge.
		proptest::prop_assert_eq!(
			admitted.bytes().map_err(fail)?,
			private.saturating_mul(GateDecomposition::ALLOCATION_BYTES)
		);
		Ok(())
	})
}

#[gtest]
fn a_shared_action_does_not_share_budgets_or_numerical_admission() -> googletest::Result<()> {
	let action = GateAction::GlobalPhase(0.25);
	let skewed = operator(2, |r, c| if r == c { 1e-8 } else { 1.0 })?.admit_unitary(
		1e-6,
		MatrixPolicy::default(),
		64,
	)?;
	let mut library = GateRecipeLibrary::default();
	let mut tolerant = inputs(1 << 20);
	tolerant.fingerprint.validation_epsilon = 1e-6;
	let mut first = Requests::new(&tolerant, 1)?.with_library(Some(&mut library));
	let shared = first.gate(&action)?;
	first.scratch(4096)?;
	first.matrix(&skewed, &[])?;
	let admitted = first.admit()?;

	let strict = inputs(4096);
	let mut second = Requests::new(&strict, 1)?.with_library(Some(&mut library));
	expect_true!(shared.shares_storage_with(&second.gate(&action)?));
	expect_true!(matches!(second.matrix(&skewed, &[]), Err(Error::Value(_))));
	expect_true!(matches!(second.scratch(4096), Err(Error::Budget { .. })));
	second.scratch(64)?;
	let report = second.admit()?.preparation_report();
	expect_eq!(report.shared_decompositions, 1);
	expect_eq!(report.matrix_pairs, 0);
	expect_eq!(report.retained_bytes, 64);
	expect_eq!(admitted.preparation_report().matrix_pairs, 1);
	expect_gt!(admitted.preparation_report().retained_bytes, 4096);
	expect_eq!(library.len(), 1);
	Ok(())
}
