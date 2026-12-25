//! Checked conversion between binary64 bit patterns and exact Dashu rationals.
use super::RBig;

/// Decode finite binary64 bits as an exact rational. Signed zero is kept by
/// the caller's source identity because a rational has only one zero.
#[must_use]
pub fn dyadic_from_bits(bits: u64) -> Option<RBig> {
	RBig::try_from(f64::from_bits(bits)).ok()
}

/// Correctly rounded binary64 conversion without intermediate integer floats.
#[must_use]
pub fn to_f64(value: &RBig) -> Option<f64> {
	Some(value.to_f64().value()).filter(|x| x.is_finite())
}

#[cfg(test)]
mod tests {
	use crate::rational::{RBig, dyadic_from_bits, to_f64};
	use dashu_int::IBig;
	use googletest::prelude::*;
	use std::ops::{Add, Mul, Neg, Shl, Sub};

	fn pow2(shift: usize) -> IBig {
		Shl::shl(IBig::ONE, shift)
	}

	#[gtest]
	fn rounds_normal_ties_to_even_and_carries_across_binade() {
		let base = pow2(53);
		// Exact midpoints at [1, 2): 1 + 2^-53 ties to even (1.0), 1 + 3*2^-53 ties to even (1 + 2^-51).
		let cases = [
			(
				RBig::from_parts_signed(Add::add(&base, IBig::ONE), base.clone()),
				0x3ff0_0000_0000_0000u64,
			),
			(
				RBig::from_parts_signed(Neg::neg(Add::add(&base, IBig::ONE)), base.clone()),
				0xbff0_0000_0000_0000u64,
			),
			(
				RBig::from_parts_signed(Add::add(&base, IBig::from(3)), base.clone()),
				0x3ff0_0000_0000_0002u64,
			),
			(
				RBig::from_parts_signed(Neg::neg(Add::add(&base, IBig::from(3))), base.clone()),
				0xbff0_0000_0000_0002u64,
			),
			// Carry from the top of [1, 2) binade into 2.0.
			(
				RBig::from_parts_signed(Sub::sub(pow2(54), IBig::ONE), base.clone()),
				2.0f64.to_bits(),
			),
			(
				RBig::from_parts_signed(Neg::neg(Sub::sub(pow2(54), IBig::ONE)), base),
				(-2.0f64).to_bits(),
			),
		];
		for (value, expected_bits) in cases {
			expect_eq!(to_f64(&value).map(f64::to_bits), Some(expected_bits));
		}
	}

	#[gtest]
	fn rounds_subnormals_and_subnormal_normal_boundary() {
		let cases = [
			(
				RBig::from_parts_signed(IBig::ONE, pow2(1074)),
				0x0000_0000_0000_0001u64,
			),
			(
				RBig::from_parts_signed(IBig::NEG_ONE, pow2(1074)),
				0x8000_0000_0000_0001u64,
			),
			(
				RBig::from_parts_signed(IBig::from(3), pow2(1075)),
				0x0000_0000_0000_0002u64,
			),
			(
				RBig::from_parts_signed(IBig::from(-3), pow2(1075)),
				0x8000_0000_0000_0002u64,
			),
			(
				RBig::from_parts_signed(IBig::from(5), pow2(1075)),
				0x0000_0000_0000_0002u64,
			),
			(
				RBig::from_parts_signed(IBig::from(-5), pow2(1075)),
				0x8000_0000_0000_0002u64,
			),
			// Largest subnormal.
			(
				RBig::from_parts_signed(Sub::sub(pow2(52), IBig::ONE), pow2(1074)),
				0x000f_ffff_ffff_ffffu64,
			),
			// Halfway between largest subnormal and smallest normal rounds to even (smallest normal).
			(
				RBig::from_parts_signed(Sub::sub(pow2(53), IBig::ONE), pow2(1075)),
				f64::MIN_POSITIVE.to_bits(),
			),
			(
				RBig::from_parts_signed(Neg::neg(Sub::sub(pow2(53), IBig::ONE)), pow2(1075)),
				(-f64::MIN_POSITIVE).to_bits(),
			),
			// Smallest normal exact.
			(
				RBig::from_parts_signed(IBig::ONE, pow2(1022)),
				f64::MIN_POSITIVE.to_bits(),
			),
		];
		for (value, expected_bits) in cases {
			expect_eq!(to_f64(&value).map(f64::to_bits), Some(expected_bits));
		}
	}

	#[gtest]
	fn preserves_signed_underflow_zero_and_collapses_rational_zero() {
		expect_eq!(dyadic_from_bits(0.0f64.to_bits()), Some(RBig::ZERO));
		expect_eq!(dyadic_from_bits((-0.0f64).to_bits()), Some(RBig::ZERO));
		expect_eq!(
			to_f64(&RBig::ZERO).map(f64::to_bits),
			Some(0.0f64.to_bits())
		);

		let underflow_cases = [
			(
				RBig::from_parts_signed(IBig::ONE, pow2(1075)),
				0.0f64.to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::NEG_ONE, pow2(1075)),
				(-0.0f64).to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::ONE, pow2(1076)),
				0.0f64.to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::NEG_ONE, pow2(1076)),
				(-0.0f64).to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::ONE, Add::add(pow2(1075), IBig::ONE)),
				0.0f64.to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::NEG_ONE, Add::add(pow2(1075), IBig::ONE)),
				(-0.0f64).to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::ONE, Sub::sub(pow2(1075), IBig::ONE)),
				0x0000_0000_0000_0001u64,
			),
			(
				RBig::from_parts_signed(IBig::NEG_ONE, Sub::sub(pow2(1075), IBig::ONE)),
				0x8000_0000_0000_0001u64,
			),
			(
				RBig::from_parts_signed(IBig::ONE, pow2(5000)),
				0.0f64.to_bits(),
			),
			(
				RBig::from_parts_signed(IBig::NEG_ONE, pow2(5000)),
				(-0.0f64).to_bits(),
			),
		];
		for (value, expected_bits) in underflow_cases {
			expect_eq!(to_f64(&value).map(f64::to_bits), Some(expected_bits));
		}
	}

	#[gtest]
	fn enforces_f64_max_and_overflow_boundary() {
		let max = Mul::mul(Sub::sub(pow2(53), IBig::ONE), pow2(971));
		let half_ulp = pow2(970);
		let below_midpoint = Sub::sub(Add::add(&max, &half_ulp), IBig::ONE);
		let midpoint = Add::add(&max, &half_ulp);
		expect_eq!(
			to_f64(&RBig::from(max.clone())).map(f64::to_bits),
			Some(f64::MAX.to_bits())
		);
		expect_eq!(
			to_f64(&RBig::from(Neg::neg(max))).map(f64::to_bits),
			Some((-f64::MAX).to_bits())
		);
		expect_eq!(
			to_f64(&RBig::from(below_midpoint.clone())).map(f64::to_bits),
			Some(f64::MAX.to_bits())
		);
		expect_eq!(
			to_f64(&RBig::from(Neg::neg(below_midpoint))).map(f64::to_bits),
			Some((-f64::MAX).to_bits())
		);
		// Exact midpoint above f64::MAX rounds to 2^1024 and must be rejected as None.
		expect_eq!(to_f64(&RBig::from(midpoint.clone())), None);
		expect_eq!(to_f64(&RBig::from(Neg::neg(midpoint))), None);
		expect_eq!(to_f64(&RBig::from(pow2(1024))), None);
		expect_eq!(to_f64(&RBig::from(Neg::neg(pow2(1024)))), None);
		expect_eq!(to_f64(&RBig::from(pow2(5000))), None);
		expect_eq!(to_f64(&RBig::from(Neg::neg(pow2(5000)))), None);
	}

	#[gtest]
	fn rejects_nonfinite_binary64_bit_patterns() {
		let nonfinite = [
			f64::INFINITY.to_bits(),
			f64::NEG_INFINITY.to_bits(),
			f64::NAN.to_bits(),
			0x7ff8_0000_0000_0001u64,
			0xfff8_0000_0000_0000u64,
			0x7ff0_0000_0000_0001u64,
			0xfff0_0000_0000_0001u64,
		];
		for bits in nonfinite {
			expect_eq!(dyadic_from_bits(bits), None);
		}
	}

	#[gtest]
	fn roundtrips_finite_binary64_bit_patterns_exactly() {
		let values = [
			0.0f64,
			1.0,
			-1.0,
			0.5,
			-0.5,
			1.5,
			-0.25,
			std::f64::consts::PI,
			-std::f64::consts::E,
			f64::MIN_POSITIVE,
			-f64::MIN_POSITIVE,
			f64::MAX,
			-f64::MAX,
			f64::from_bits(0x0000_0000_0000_0001),
			f64::from_bits(0x8000_0000_0000_0001),
			f64::from_bits(0x000f_ffff_ffff_ffff),
			f64::from_bits(0x800f_ffff_ffff_ffff),
			f64::from_bits(0x0010_0000_0000_0001),
			f64::from_bits(0x7fef_ffff_ffff_fffe),
			1e-300,
			-1e-300,
			1e300,
			-1e300,
		];
		for value in values {
			let bits = value.to_bits();
			let decoded = dyadic_from_bits(bits);
			expect_true!(decoded.is_some());
			if let Some(ratio) = decoded {
				expect_eq!(to_f64(&ratio).map(f64::to_bits), Some(bits));
			}
		}
		expect_eq!(
			dyadic_from_bits(1.5f64.to_bits()),
			Some(RBig::from_parts_signed(IBig::from(3), IBig::from(2)))
		);
		expect_eq!(
			dyadic_from_bits((-0.25f64).to_bits()),
			Some(RBig::from_parts_signed(IBig::NEG_ONE, IBig::from(4)))
		);
		expect_eq!(
			dyadic_from_bits(1u64),
			Some(RBig::from_parts_signed(IBig::ONE, pow2(1074)))
		);
	}
}
