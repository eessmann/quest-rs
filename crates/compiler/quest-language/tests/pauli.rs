use googletest::prelude::*;
use quest_language::pauli::{Pauli, PauliString, PauliSum, PauliSumLimits};
use quest_language::rational::RBig;

#[gtest]
fn reordered_terms_have_one_sum_with_identity_and_only_exact_zeros_removed() -> Result<()> {
	let limits = PauliSumLimits::default();
	let terms = vec![
		("ZI".parse()?, "1/3".parse()?),
		("IZ".parse()?, RBig::from(-2)),
		("II".parse()?, RBig::ONE),
		("IY".parse()?, RBig::from(2)),
		("IX".parse()?, RBig::from(3)),
		("IZ".parse()?, RBig::from(2)),
		("ZI".parse()?, "1/6".parse()?),
	];
	let sum = PauliSum::new(2, terms.clone(), limits)?;
	expect_eq!(sum.width(), 2);
	expect_eq!(
		sum.terms(),
		&[
			("II".parse()?, RBig::ONE),
			("IX".parse()?, RBig::from(3)),
			("IY".parse()?, RBig::from(2)),
			("ZI".parse()?, "1/2".parse()?),
		]
	);
	for mut input in [terms.clone(), terms.into_iter().rev().collect()] {
		for _ in 0..input.len() {
			input.rotate_left(1);
			expect_eq!(PauliSum::new(2, input.clone(), limits)?, sum);
		}
	}
	let zero = PauliSum::new(
		0,
		vec![("".parse()?, RBig::ONE), ("".parse()?, RBig::from(-1))],
		limits,
	)?;
	expect_true!(zero.terms().is_empty());
	expect_eq!(zero, PauliSum::new(0, vec![], limits)?);
	expect_ne!(zero, PauliSum::new(1, vec![], limits)?);
	let x = "X".parse::<PauliString>()?;
	let ix = "IX".parse()?;
	expect_true!(x.product(&ix).is_err());
	expect_true!(x.commutes_with(&ix).is_err());
	expect_true!(PauliSum::new(2, vec![(ix, RBig::ONE), (x, RBig::ZERO)], limits).is_err());
	Ok(())
}

#[gtest]
fn text_starts_at_the_highest_qubit_and_pairs_may_omit_identities() -> Result<()> {
	let text: PauliString = "ZX".parse()?;
	expect_eq!(text.width(), 2);
	expect_eq!(text.letter(0), Some(Pauli::X));
	expect_eq!(text.letter(1), Some(Pauli::Z));
	expect_eq!(text.letter(2), None);
	expect_eq!(
		text,
		PauliString::from_pairs(2, [(0, Pauli::X), (1, Pauli::Z)])?
	);
	expect_ne!("X".parse::<PauliString>()?, "IX".parse::<PauliString>()?);
	let wide = PauliString::from_pairs(131, [(130, Pauli::Y), (65, Pauli::I), (0, Pauli::Z)])?;
	expect_eq!(wide.to_string(), format!("Y{}Z", "I".repeat(129)));
	expect_eq!(wide, wide.to_string().parse::<PauliString>()?);
	expect_eq!("".parse::<PauliString>()?, PauliString::from_pairs(0, [])?);
	expect_true!(PauliString::from_pairs(1, [(1, Pauli::X)]).is_err());
	expect_true!(PauliString::from_pairs(1, [(0, Pauli::I), (0, Pauli::Z)]).is_err());
	expect_true!("-X".parse::<PauliString>().is_err());
	Ok(())
}

mod reference {
	#![allow(
		clippy::arithmetic_side_effects,
		clippy::indexing_slicing,
		reason = "Matrices are at most 8 by 8 with Gaussian integer entries of modulus at most one"
	)]
	use super::*;
	use num_complex::Complex;

	type Scalar = Complex<i32>;
	type Matrix = Vec<Vec<Scalar>>;
	const ZERO: Scalar = Scalar::new(0, 0);
	const ONE: Scalar = Scalar::new(1, 0);
	const I: Scalar = Scalar::new(0, 1);

	fn tensor(left: &Matrix, right: [[Scalar; 2]; 2]) -> Matrix {
		let n = 2 * left.len();
		(0..n)
			.map(|r| {
				(0..n)
					.map(|c| left[r / 2][c / 2] * right[r % 2][c % 2])
					.collect()
			})
			.collect()
	}

	fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
		a.iter()
			.map(|row| {
				(0..b.len())
					.map(|c| row.iter().zip(b).map(|(a, b)| a * b[c]).sum())
					.collect()
			})
			.collect()
	}

	#[gtest]
	fn products_and_commutation_match_every_matrix_through_three_qubits() -> Result<()> {
		let basis = [
			("I", [[ONE, ZERO], [ZERO, ONE]]),
			("X", [[ZERO, ONE], [ONE, ZERO]]),
			("Y", [[ZERO, -I], [I, ZERO]]),
			("Z", [[ONE, ZERO], [ZERO, -ONE]]),
		];
		let mut matrices = vec![(String::new(), vec![vec![ONE]])];
		for width in 0..=3 {
			for (left, a) in &matrices {
				let p: PauliString = left.parse()?;
				expect_eq!(p.width(), width);
				expect_eq!(p.to_string(), *left);
				for (q, letter) in left.chars().rev().enumerate() {
					expect_eq!(format!("{:?}", p.letter(q).or_fail()?), letter.to_string());
				}
				for (right, b) in &matrices {
					let q = right.parse()?;
					let ab = multiply(a, b);
					expect_eq!(
						p.commutes_with(&q)?,
						ab == multiply(b, a),
						"{left} and {right}"
					);
					let (power, product) = p.product(&q)?;
					let phase = [ONE, I, -ONE, -I][usize::from(power)];
					let label = product.to_string();
					let (_, matrix) = matrices.iter().find(|(s, _)| *s == label).or_fail()?;
					for (actual, expected) in matrix.iter().flatten().zip(ab.iter().flatten()) {
						expect_eq!(
							phase * actual,
							*expected,
							"{left} × {right} = i^{power} {label}"
						);
					}
				}
			}
			if width < 3 {
				matrices = matrices
					.iter()
					.flat_map(|(text, a)| {
						basis.map(|(letter, b)| (format!("{text}{letter}"), tensor(a, b)))
					})
					.collect();
			}
		}
		Ok(())
	}
}

#[gtest]
fn limits_apply_before_allocating_even_when_equal_strings_would_combine() -> Result<()> {
	use quest_language::pauli::Error;
	let default = PauliSumLimits::default();
	expect_eq!(default.max_coefficient_bits, 16_384);
	let wide = RBig::from(std::ops::Shl::shl(dashu_int::IBig::ONE, 1023usize));
	let terms = vec![("X".parse()?, wide.clone()), ("X".parse()?, wide.clone())];
	let exact = PauliSumLimits {
		max_terms: 2,
		max_coefficient_bits: 1025,
	};
	expect_eq!(PauliSum::new(1, terms.clone(), exact)?.terms().len(), 1);
	for (limits, error) in [
		(
			PauliSumLimits {
				max_terms: 1,
				..exact
			},
			Error::TermLimit,
		),
		(
			PauliSumLimits {
				max_coefficient_bits: 1023,
				..exact
			},
			Error::CoefficientLimit,
		),
		(
			PauliSumLimits {
				max_coefficient_bits: 1024,
				..exact
			},
			Error::CoefficientLimit,
		),
	] {
		let input = terms.clone();
		let mut result = None;
		let stats = allocation_counter::measure(|| {
			result = Some(PauliSum::new(1, input, limits));
		});
		expect_eq!(result, Some(Err(error)));
		expect_eq!(stats.count_total, 0);
	}
	let cancel = vec![
		("X".parse()?, wide.clone()),
		("X".parse()?, std::ops::Neg::neg(wide)),
	];
	expect_true!(
		PauliSum::new(
			1,
			cancel,
			PauliSumLimits {
				max_coefficient_bits: 1024,
				..exact
			}
		)?
		.terms()
		.is_empty()
	);
	Ok(())
}

#[gtest]
fn binary64_weights_are_exact_and_rejected_before_conversion_if_out_of_budget() -> Result<()> {
	use quest_language::pauli::Error;
	let limits = PauliSumLimits::default();
	for value in [f64::from_bits(1), -f64::MIN_POSITIVE, -0.1, f64::MAX] {
		let sum = PauliSum::from_f64(0, vec![("".parse()?, value)], limits)?;
		let (_, weight) = sum.terms().first().or_fail()?;
		expect_eq!(
			quest_language::rational::to_f64(weight).map(f64::to_bits),
			Some(value.to_bits())
		);
	}
	let tiny = f64::from_bits(1);
	let sum = PauliSum::from_f64(
		1,
		vec![
			("Y".parse()?, f64::MAX),
			("Y".parse()?, tiny),
			("Y".parse()?, -f64::MAX),
			("I".parse()?, -0.0),
		],
		limits,
	)?;
	expect_eq!(
		sum.terms(),
		&[(
			"Y".parse()?,
			RBig::from_parts_signed(
				1.into(),
				std::ops::Shl::shl(dashu_int::IBig::ONE, 1074usize)
			)
		)]
	);
	let limits = PauliSumLimits {
		max_coefficient_bits: 1074,
		..limits
	};
	for (value, error) in [
		(tiny, Error::CoefficientLimit),
		(f64::NAN, Error::NonFinite),
		(f64::INFINITY, Error::NonFinite),
		(f64::NEG_INFINITY, Error::NonFinite),
	] {
		let input = vec![("I".parse()?, f64::MAX), ("Y".parse()?, value)];
		let mut result = None;
		let stats = allocation_counter::measure(|| {
			result = Some(PauliSum::from_f64(1, input, limits));
		});
		expect_eq!(result, Some(Err(error)));
		expect_eq!(stats.count_total, 0);
	}
	Ok(())
}

#[gtest]
fn commuting_check_reports_the_first_offending_pair_in_canonical_order() -> Result<()> {
	let sum = |labels: &[&str]| {
		let terms = labels
			.iter()
			.map(|s| Ok((s.parse()?, RBig::ONE)))
			.collect::<std::result::Result<_, quest_language::pauli::Error>>()?;
		PauliSum::new(2, terms, PauliSumLimits::default())
	};
	let commuting = sum(&["II", "XX", "YY", "ZZ"])?;
	expect_eq!(commuting.first_noncommuting_pair(), None);
	let mixed = sum(&["ZI", "II", "IZ", "IX", "XI", "IY"])?;
	expect_eq!(
		mixed.first_noncommuting_pair(),
		Some((&"IX".parse()?, &"IY".parse()?))
	);
	Ok(())
}
