//! Checked conversion between binary64 bit patterns and exact Dashu rationals.
use super::RBig;
use dashu_base::{BitTest, Signed, UnsignedAbs};
use dashu_int::IBig;

/// Decode finite binary64 bits as an exact rational. Signed zero is kept by
/// the caller's source identity because a rational has only one zero.
#[must_use]
pub fn dyadic_from_bits(bits: u64) -> Option<RBig> {
	let parts = quest_mathcore::dyadic::parts(f64::from_bits(bits))?;
	let mantissa = parts.mantissa();
	if mantissa == 0 {
		return Some(RBig::ZERO);
	}
	let shift = parts.exponent();
	let mut numerator = IBig::from(mantissa);
	let mut denominator = IBig::from(1);
	if shift >= 0 {
		numerator = std::ops::Shl::shl(numerator, usize::try_from(shift).ok()?);
	} else {
		denominator = std::ops::Shl::shl(denominator, usize::try_from(shift.unsigned_abs()).ok()?);
	}
	if parts.negative() {
		numerator = std::ops::Neg::neg(numerator);
	}
	Some(RBig::from_parts_signed(numerator, denominator))
}

/// Correctly rounded binary64 conversion without intermediate integer floats.
#[must_use]
pub fn to_f64(value: &RBig) -> Option<f64> {
	if value.numerator().is_zero() {
		return Some(0.0);
	}
	let negative = value.numerator().is_negative();
	let numerator = &value.numerator().unsigned_abs();
	let denominator = value.denominator();
	let mut exponent = i128::try_from(numerator.bit_len())
		.ok()?
		.checked_sub(i128::try_from(denominator.bit_len()).ok()?)?;
	let sign = if negative { 0x8000_0000_0000_0000 } else { 0 };
	if exponent > 1024 {
		return None;
	}
	if exponent < -1075 {
		return Some(f64::from_bits(sign));
	}
	let below_power = if exponent >= 0 {
		numerator < &std::ops::Shl::shl(denominator, usize::try_from(exponent).ok()?)
	} else {
		std::ops::Shl::shl(numerator, usize::try_from(exponent.checked_neg()?).ok()?) < *denominator
	};
	if below_power {
		exponent = exponent.checked_sub(1)?;
	}
	let scale = if exponent < -1022 {
		1074
	} else {
		52i128.checked_sub(exponent)?
	};
	let (scaled_numerator, scaled_denominator) = if scale >= 0 {
		(
			std::ops::Shl::shl(numerator, usize::try_from(scale).ok()?),
			denominator.clone(),
		)
	} else {
		(
			numerator.clone(),
			std::ops::Shl::shl(denominator, usize::try_from(scale.checked_neg()?).ok()?),
		)
	};
	let quotient = std::ops::Div::div(&scaled_numerator, &scaled_denominator);
	let remainder = std::ops::Rem::rem(&scaled_numerator, &scaled_denominator);
	let twice_remainder = std::ops::Shl::shl(remainder, 1usize);
	let mut mantissa = u64::try_from(quotient).ok()?;
	if twice_remainder > scaled_denominator
		|| (twice_remainder == scaled_denominator && mantissa & 1 == 1)
	{
		mantissa = mantissa.checked_add(1)?;
	}
	if exponent < -1022 {
		return Some(f64::from_bits(sign | mantissa));
	}
	if mantissa == 0x0020_0000_0000_0000 {
		mantissa >>= 1;
		exponent = exponent.checked_add(1)?;
	}
	if exponent > 1023 {
		return None;
	}
	let stored_exponent = u64::try_from(exponent.checked_add(1023)?).ok()?;
	let fraction = mantissa.checked_sub(0x0010_0000_0000_0000)?;
	Some(f64::from_bits(
		sign | stored_exponent.checked_shl(52)? | fraction,
	))
}
