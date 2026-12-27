use super::*;
use quest_compile::dispatch_recipe::MatrixRecipe;

#[gtest]
fn unitary_evidence_past_the_snapshot_epsilon_is_rejected() -> googletest::Result<()> {
	// Rows of norm sqrt(1 + 1e-16): unitary within 1e-6, not within 1e-12.
	let skewed = operator(2, |row, col| match (row, col) {
		(0, 0) | (1, 1) => 1.0,
		(0, 1) => 1e-8,
		_ => 0.0,
	})?
	.admit_unitary(1e-6, MatrixPolicy::default(), 64)?;
	let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
	expect_true!(matches!(
		requests.matrix(&skewed, &[]),
		Err(Error::Value(_))
	));
	let mut tolerant = inputs(usize::MAX);
	tolerant.fingerprint.validation_epsilon = 1e-6;
	expect_true!(Requests::new(&tolerant, 2)?.matrix(&skewed, &[]).is_ok());
	Ok(())
}

#[gtest]
fn repeated_unitary_requests_still_validate_evidence_and_control_width() -> googletest::Result<()> {
	let skewed = operator(2, |row, col| if row == col { 1e-8 } else { 1.0 })?.admit_unitary(
		1e-6,
		MatrixPolicy::default(),
		64,
	)?;
	let mut tolerant = inputs(usize::MAX);
	tolerant.fingerprint.validation_epsilon = 1e-6;
	let mut requests = Requests::new(&tolerant, 2)?;
	let first = requests.matrix(&skewed, &[false])?;
	let charged = requests.budget.estimate.total()?;
	expect_true!(requests.matrix(&skewed, &[true, false]).is_err());
	let strict = inputs(usize::MAX);
	for profile in [[false], [true]] {
		expect_true!(matches!(
			requests.matrices.request(
				Source::Standalone(&skewed),
				&profile,
				2,
				&strict,
				&mut requests.budget
			),
			Err(Error::Value(_))
		));
	}
	expect_eq!(requests.matrix(&skewed, &[false])?, first);
	expect_eq!(requests.charged()?, charged);
	expect_lt!(requests.admit()?.bytes()?, charged);
	Ok(())
}

#[gtest]
fn a_variant_is_one_matrix_under_one_exact_signed_profile() -> googletest::Result<()> {
	let matrix = swap()?;
	let mut requests = Requests::new(&inputs(usize::MAX), 3)?;
	let first = requests.matrix(&matrix, &[false, true])?;
	let charged = requests.budget.estimate.kind(Kind::MatrixVariant);
	let dimension = MatrixRecipe::new(&matrix, &[false, true])?.dimension();
	let square = dimension.checked_mul(dimension).ok_or(Error::Overflow)?;
	expect_true!(charged.bytes >= bytes_for(square, 10)?);
	// A clone shares the storage: the same variant, charged once.
	expect_eq!(requests.matrix(&matrix.clone(), &[false, true])?, first);
	expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant), charged);
	// Another profile, or equal values in other storage, is another variant.
	expect_ne!(requests.matrix(&matrix, &[true, false])?, first);
	expect_ne!(requests.matrix(&swap()?, &[false, true])?, first);
	expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant).count, 3);
	let mut gpu = inputs(usize::MAX);
	gpu.gpu = true;
	let mut on_gpu = Requests::new(&gpu, 3)?;
	on_gpu.matrix(&matrix, &[false, true])?;
	expect_gt!(
		on_gpu.budget.estimate.kind(Kind::MatrixVariant).bytes,
		charged.bytes
	);
	Ok(())
}

#[gtest]
fn a_scalar_embeds_natively_and_an_oversized_profile_publishes_nothing() -> googletest::Result<()> {
	let scalar = operator(1, |_, _| 1.0)?;
	let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
	requests.matrix(&scalar, &[])?;
	expect_true!(requests.budget.estimate.kind(Kind::MatrixVariant).bytes >= bytes_for(2, 10)?);
	let before = requests.budget.estimate.kind(Kind::MatrixVariant);
	let controls = vec![false; usize::try_from(usize::BITS)?];
	expect_true!(requests.matrix(&scalar, &controls).is_err());
	expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant), before);
	Ok(())
}

#[gtest]
fn unitary_evidence_is_its_own_cheaper_variant() -> googletest::Result<()> {
	let general = swap()?;
	let unitary = general
		.clone()
		.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	let profile = [false, true, true];
	let mut requests = Requests::new(&inputs(usize::MAX), 4)?;
	let general_id = requests.matrix(&general, &profile)?;
	let general_bytes = requests.budget.estimate.kind(Kind::MatrixVariant).bytes;
	let unitary_id = requests.matrix(&unitary, &profile)?;
	let unitary_bytes = requests
		.budget
		.estimate
		.kind(Kind::MatrixVariant)
		.bytes
		.checked_sub(general_bytes)
		.ok_or(Error::Overflow)?;
	expect_ne!(unitary_id, general_id);
	expect_gt!(unitary_bytes, 0);
	expect_lt!(unitary_bytes.saturating_mul(2), general_bytes);
	expect_eq!(requests.matrix(&unitary.clone(), &profile)?, unitary_id);
	Ok(())
}

#[gtest]
fn a_compacted_owned_matrix_fits_the_same_budget_as_a_copied_view() -> googletest::Result<()> {
	let mut source = faer::Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.0));
	source
		.try_reserve(65_536, 4)
		.map_err(|_| Error::Allocation)?;
	let compact = NumericalOperator::from_view(&source, MatrixPolicy::default())?;
	let owned = NumericalOperator::from_owned(source)?;

	let mut reference = Requests::new(&inputs(1 << 20), 2)?;
	reference.matrix(&compact, &[false])?;
	let peak = reference.charged()?;
	let bytes = reference.admit()?.bytes()?;
	let mut short = Requests::new(&inputs(peak.saturating_sub(1)), 2)?;
	expect_true!(matches!(
		short.matrix(&owned, &[false]),
		Err(Error::Budget { .. })
	));
	expect_eq!(short.admit()?.bytes()?, 0);
	let mut exact = Requests::new(&inputs(peak), 2)?;
	exact.matrix(&owned, &[false])?;
	expect_eq!(exact.admit()?.bytes()?, bytes);
	Ok(())
}

#[gtest]
fn native_controls_charge_each_profile_but_only_one_pair_per_storage_and_evidence()
-> googletest::Result<()> {
	let matrix = swap()?;
	let admit = |matrix: NumericalOperator, tolerance| {
		matrix.admit_unitary(tolerance, MatrixPolicy::default(), 64)
	};
	let unitary = admit(matrix.clone(), 1e-12)?;
	let new_evidence = admit(matrix, 1e-10)?;
	let other_storage = admit(swap()?, 1e-12)?;
	let mut one = Requests::new(&inputs(usize::MAX), 3)?;
	one.matrix(&unitary, &[false, true])?;
	let bytes = one.admit()?.bytes()?;
	let mut two = Requests::new(&inputs(usize::MAX), 3)?;
	two.matrix(&unitary, &[false, true])?;
	two.matrix(&unitary, &[true, false])?;
	// While growing, the old descriptor can coexist with its replacement.
	let steady = two.charged()?;
	let peak = steady
		.checked_add(size_of::<(usize, Vec<i32>)>())
		.ok_or(Error::Overflow)?;
	let shared = two.admit()?.bytes()?;
	expect_gt!(shared, bytes);
	expect_lt!(shared, bytes.saturating_mul(2));

	let mut short = Requests::new(&inputs(peak.saturating_sub(1)), 3)?;
	short.matrix(&unitary, &[false, true])?;
	expect_true!(matches!(
		short.matrix(&unitary, &[true, false]),
		Err(Error::Budget { .. })
	));
	expect_eq!(short.admit()?.bytes()?, bytes);

	let mut limited = Requests::new(&inputs(peak), 3)?;
	let first = limited.matrix(&unitary, &[false, true])?;
	for different in [&new_evidence, &other_storage] {
		expect_true!(matches!(
			limited.matrix(different, &[true, false]),
			Err(Error::Budget { .. })
		));
	}
	let second = limited.matrix(&unitary, &[true, false])?;
	expect_ne!(first, second);
	expect_eq!(first, limited.matrix(&unitary.clone(), &[false, true])?);
	expect_true!(limited.matrix(&unitary, &[]).is_err());
	expect_eq!(limited.charged()?, steady);
	expect_eq!(limited.admit()?.bytes()?, shared);
	Ok(())
}

#[gtest]
fn a_cloned_matrix_on_other_targets_is_one_variant() -> googletest::Result<()> {
	// Targets are not part of the key: instructions on any wires share the variant.
	let matrix = swap()?;
	let mut requests = Requests::new(&inputs(usize::MAX), 6)?;
	let ids = [
		requests.matrix(&matrix, &[])?,
		requests.matrix(&matrix.clone(), &[])?,
		requests.matrix(&matrix, &[true])?,
		requests.matrix(&matrix.clone(), &[true])?,
	];
	expect_eq!(ids[0], ids[1]);
	expect_eq!(ids[2], ids[3]);
	expect_ne!(ids[0], ids[2]);
	expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant).count, 2);
	Ok(())
}

#[gtest]
fn only_native_handles_source_and_signed_profiles_survive_upload() -> googletest::Result<()> {
	use crate::execution::NativeMatrix;
	const EXPECTED: usize = size_of::<[[Complex64; 4]; 10]>()
		+ size_of::<NativeMatrix>()
		+ size_of::<[(usize, Vec<i32>); 2]>()
		+ size_of::<[i32; 2]>();
	let matrix = swap()?.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
	requests.matrix(&matrix, &[true])?;
	requests.matrix(&matrix, &[false])?;
	// One 2x2 CPU pair has a ten-copy native allowance. The two signed
	// dispatch records each keep a pair index, a vector and one control.
	let report = requests.admit()?.preparation_report();
	expect_eq!((report.matrix_variants, report.matrix_pairs), (2, 1));
	expect_eq!(
		report.retained_bytes.checked_sub(matrix.bytes()),
		Some(EXPECTED)
	);
	Ok(())
}
