use faer::{Mat, mat};
use googletest::prelude::*;
use quest_compile::language::rational::RBig;
use quest_qsvt::encoding::{PauliLimits, decompose_pauli};
use quest_qsvt::{Complex64, Error};

const fn c(x: f64) -> Complex64 {
	Complex64::new(x, 0.0)
}

#[gtest]
fn decomposition_uses_trace_convention_for_complex_nonhermitian_matrix() -> Result<()> {
	// A=[[1,2i],[3,4]] gives I=2.5, X=1.5+i, Y=-1-1.5i, Z=-1.5.
	let a = mat![[c(1.0), Complex64::new(0.0, 2.0)], [c(3.0), c(4.0)]];
	let (dimension, h, k) = decompose_pauli(a.as_ref(), PauliLimits::default())?.into_parts();
	expect_eq!(dimension, 2);
	expect_eq!(h.width(), 1);
	expect_eq!(
		h.terms(),
		&[
			("I".parse()?, "5/2".parse()?),
			("X".parse()?, "3/2".parse()?),
			("Y".parse()?, RBig::from(-1)),
			("Z".parse()?, "-3/2".parse()?),
		]
	);
	expect_eq!(k.width(), 1);
	expect_eq!(
		k.terms(),
		&[("X".parse()?, RBig::ONE), ("Y".parse()?, "-3/2".parse()?),]
	);
	Ok(())
}

#[gtest]
fn two_qubit_tensor_order_is_little_endian() -> Result<()> {
	let a = Mat::from_fn(4, 4, |r, col| {
		if r == (col ^ 1) {
			if col & 2 == 0 { c(1.0) } else { c(-1.0) }
		} else {
			c(0.0)
		}
	});
	let d = decompose_pauli(a.as_ref(), PauliLimits::default())?;
	expect_eq!(d.h().terms(), &[("ZX".parse()?, RBig::ONE)]);
	expect_true!(d.k().terms().is_empty());
	Ok(())
}

#[gtest]
fn scalar_zero_shape_nonfinite_and_resource_boundaries_are_explicit() -> Result<()> {
	let a = mat![[c(3.0)]];
	let d = decompose_pauli(a.as_ref(), PauliLimits::default())?;
	expect_eq!(d.dimension(), 1);
	expect_eq!(d.h().terms(), &[("".parse()?, RBig::from(3))]);
	expect_eq!(d.k().width(), 0);
	expect_true!(d.k().terms().is_empty());
	for (rows, cols) in [(0, 0), (2, 3)] {
		let invalid = Mat::from_fn(rows, cols, |_, _| c(0.0));
		expect_true!(matches!(
			decompose_pauli(invalid.as_ref(), PauliLimits::default()),
			Err(Error::Space(_))
		));
	}
	for entry in [c(f64::NAN), Complex64::new(0.0, f64::INFINITY)] {
		let invalid = Mat::from_fn(2, 2, |_, _| entry);
		expect_true!(matches!(
			decompose_pauli(invalid.as_ref(), PauliLimits::default()),
			Err(Error::NonFinite)
		));
	}
	expect_true!(matches!(
		decompose_pauli(
			a.as_ref(),
			PauliLimits {
				max_work: 0,
				..PauliLimits::default()
			}
		),
		Err(Error::Budget(_))
	));
	Ok(())
}

#[gtest]
fn decomposition_preserves_subnormal_identity_and_finite_huge_averages() -> Result<()> {
	for value in [f64::from_bits(1), f64::MAX] {
		let a = Mat::from_fn(2, 2, |r, col| if r == col { c(value) } else { c(0.0) });
		let d = decompose_pauli(a.as_ref(), PauliLimits::default())?;
		expect_eq!(d.h().terms(), &[("I".parse()?, RBig::try_from(value)?)]);
		expect_true!(d.k().terms().is_empty());
	}
	Ok(())
}

mod reference {
	#![allow(
		clippy::arithmetic_side_effects,
		clippy::indexing_slicing,
		reason = "Small independent tensor products use exact rational and Gaussian integer arithmetic"
	)]
	use super::*;
	use num_complex::Complex;
	use quest_compile::language::pauli::{Pauli, PauliSum};

	// Multiply entries of explicit 2×2 matrices in the tensor product.
	fn entry(sum: &PauliSum, row: usize, col: usize) -> Result<(RBig, RBig)> {
		let zero = Complex::new(0_i32, 0);
		let one = Complex::new(1, 0);
		let i = Complex::new(0, 1);
		let (mut re, mut im) = (RBig::ZERO, RBig::ZERO);
		for (p, weight) in sum.terms() {
			let mut factor = one;
			for q in 0..sum.width() {
				let matrix = match p.letter(q).or_fail()? {
					Pauli::I => [[one, zero], [zero, one]],
					Pauli::X => [[zero, one], [one, zero]],
					Pauli::Y => [[zero, -i], [i, zero]],
					Pauli::Z => [[one, zero], [zero, -one]],
				};
				factor *= matrix[(row >> q) & 1][(col >> q) & 1];
			}
			re += weight * RBig::from(factor.re);
			im += weight * RBig::from(factor.im);
		}
		Ok((re, im))
	}

	fn compare(a: &Mat<Complex64>, hermitian: bool) -> Result<()> {
		let d = decompose_pauli(a.as_ref(), PauliLimits::default())?;
		let padded = a.nrows().next_power_of_two();
		expect_eq!(d.dimension(), a.nrows());
		verify_eq!(1usize << d.h().width(), padded)?;
		verify_eq!(d.k().width(), d.h().width())?;
		expect_eq!(d.k().terms().is_empty(), hermitian);
		for r in 0..padded {
			for col in 0..padded {
				let expected = if r < a.nrows() && col < a.ncols() {
					a[(r, col)]
				} else {
					c(0.0)
				};
				let (hr, hi) = entry(d.h(), r, col)?;
				let (kr, ki) = entry(d.k(), r, col)?;
				expect_eq!(
					(hr - ki, hi + kr),
					(RBig::try_from(expected.re)?, RBig::try_from(expected.im)?),
					"entry ({r}, {col})"
				);
			}
		}
		Ok(())
	}

	#[gtest]
	fn random_square_inputs_and_their_zero_padding_reconstruct_exactly() -> Result<()> {
		let mut seed = 143u32;
		let mut draw = || {
			seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
			f64::from(i32::from_ne_bytes(seed.to_ne_bytes())) / 7.0
		};
		for n in 1..=8 {
			let a = Mat::from_fn(n, n, |_, _| Complex64::new(draw(), draw()));
			compare(&a, false)?;
			let hermitian = Mat::from_fn(n, n, |r, col| match r.cmp(&col) {
				std::cmp::Ordering::Less => a[(r, col)],
				std::cmp::Ordering::Equal => c(a[(r, col)].re),
				std::cmp::Ordering::Greater => a[(col, r)].conj(),
			});
			compare(&hermitian, true)?;
		}
		// The original two-qubit regression includes rounded thirds and sevenths.
		let a = Mat::from_fn(4, 4, |r, col| {
			let values = [0.0, 1.0, 2.0, 3.0];
			Complex64::new(
				4.0_f64.mul_add(values[r], values[col]) / 7.0,
				(values[r] - values[col]) / 3.0,
			)
		});
		compare(&a, false)
	}
}

fn measured<T>(operation: impl FnOnce() -> T) -> Result<(T, allocation_counter::AllocationInfo)> {
	let mut result = None;
	// Close the thread-local counter even when a test panics.
	let stats = allocation_counter::measure(|| {
		result = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
			operation,
		)));
	});
	let result = result
		.or_fail()?
		.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
	Ok((result, stats))
}

#[gtest]
fn the_default_byte_limit_admits_padded_dimension_128_even_for_zero_inputs() -> Result<()> {
	let limits = PauliLimits::default();
	let largest = Mat::from_fn(128, 128, |_, _| c(0.0));
	let result = decompose_pauli(largest.as_ref(), limits)?;
	expect_eq!(result.h().width(), 7);
	expect_eq!(result.k().width(), 7);
	let larger = Mat::from_fn(129, 129, |_, _| c(0.0));
	let (result, stats) = measured(|| decompose_pauli(larger.as_ref(), limits))?;
	expect_true!(matches!(result, Err(Error::Budget(_))));
	expect_eq!(stats.count_total, 0);
	Ok(())
}

#[gtest]
fn padded_worst_case_and_all_finite_entries_are_checked_before_allocation() -> Result<()> {
	use quest_compile::language::pauli::PauliSumLimits;
	let zero = Mat::from_fn(3, 3, |_, _| c(0.0));
	let exact = PauliLimits {
		sum: PauliSumLimits {
			max_terms: 16,
			max_coefficient_bits: 2100,
		},
		..PauliLimits::default()
	};
	let output = decompose_pauli(zero.as_ref(), exact)?;
	expect_true!(output.h().terms().is_empty());
	expect_true!(output.k().terms().is_empty());
	for short in [
		PauliLimits {
			max_work: 1,
			..exact
		},
		PauliLimits {
			max_bytes: 1,
			..exact
		},
		PauliLimits {
			sum: PauliSumLimits {
				max_terms: 15,
				..exact.sum
			},
			..exact
		},
		PauliLimits {
			sum: PauliSumLimits {
				max_coefficient_bits: 2099,
				..exact.sum
			},
			..exact
		},
	] {
		let (result, stats) = measured(|| decompose_pauli(zero.as_ref(), short))?;
		expect_true!(matches!(result, Err(Error::Budget(_))));
		expect_eq!(stats.count_total, 0);
	}
	let invalid = Mat::from_fn(3, 3, |r, col| {
		if (r, col) == (1, 2) {
			c(f64::NAN)
		} else {
			c(f64::MAX)
		}
	});
	let (result, stats) = measured(|| decompose_pauli(invalid.as_ref(), exact))?;
	expect_true!(matches!(result, Err(Error::NonFinite)));
	expect_eq!(stats.count_total, 0);
	Ok(())
}
