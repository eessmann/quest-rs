use super::{Error, PauliString};
use crate::rational::{RBig, dyadic_from_bits};
use dashu_base::{BitTest, FloatEncoding};
use std::ops::Add;

/// Bounds on construction of one Pauli sum.
#[derive(Debug, Clone, Copy)]
pub struct PauliSumLimits {
	/// Number of terms supplied, counting duplicates and zeros.
	pub max_terms: usize,
	/// Bit limit for each numerator and denominator. Addition must fit
	/// before reduction, including a possible carry in the numerator.
	pub max_coefficient_bits: u64,
}

impl PauliSumLimits {
	fn admit<T>(
		self,
		width: usize,
		terms: &[(PauliString, T)],
		bits: impl Fn(&T) -> Result<usize, Error>,
	) -> Result<(), Error> {
		if terms.len() > self.max_terms {
			return Err(Error::TermLimit);
		}
		for (p, weight) in terms {
			p.ensure_width(width)?;
			self.admit_bits(bits(weight)?)?;
		}
		Ok(())
	}

	fn admit_bits(self, bits: usize) -> Result<(), Error> {
		if u64::try_from(bits).unwrap_or(u64::MAX) > self.max_coefficient_bits {
			return Err(Error::CoefficientLimit);
		}
		Ok(())
	}

	// Bound the cross products before asking Dashu to allocate them. Equal
	// denominators need only one addition. Opposite signs cannot carry.
	fn add(self, a: &RBig, b: &RBig) -> Result<RBig, Error> {
		if a.is_zero() {
			return Ok(b.clone());
		}
		let (an, ad) = (a.numerator().bit_len(), a.denominator().bit_len());
		let (bn, bd) = (b.numerator().bit_len(), b.denominator().bit_len());
		let numerator = if a.denominator() == b.denominator() {
			an.max(bn)
		} else {
			self.admit_bits(ad.saturating_add(bd))?;
			an.saturating_add(bd).max(bn.saturating_add(ad))
		};
		let carry = usize::from(a.numerator().sign() == b.numerator().sign());
		self.admit_bits(numerator.saturating_add(carry))?;
		Ok(a.add(b))
	}
}

// Count reduced numerator and denominator bits before allocating either.
fn binary64_bits(value: f64) -> Result<usize, Error> {
	let (mantissa, exponent) = value.decode().map_err(|_| Error::NonFinite)?;
	if mantissa == 0 {
		return Ok(1);
	}
	let shift = usize::from(exponent.unsigned_abs());
	if exponent >= 0 {
		return Ok(mantissa.bit_len().saturating_add(shift));
	}
	let zeros = usize::try_from(mantissa.trailing_zeros()).map_err(|_| Error::CoefficientLimit)?;
	Ok(mantissa
		.bit_len()
		.max(shift.saturating_add(1))
		.saturating_sub(zeros.min(shift)))
}

impl Default for PauliSumLimits {
	fn default() -> Self {
		Self {
			max_terms: 1 << 20,
			max_coefficient_bits: quest_mathcore::exact::Limits::default().max_coefficient_bits,
		}
	}
}

/// A Hermitian operator with exact real weights. An empty sum is zero at its width.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PauliSum {
	width: usize,
	terms: Vec<(PauliString, RBig)>,
}

impl PauliSum {
	/// Combine equal strings and drop only exact zeros, keeping any identity offset.
	///
	/// # Errors
	/// Rejects width mismatches or terms exceeding the supplied limits.
	pub fn new(
		width: usize,
		terms: Vec<(PauliString, RBig)>,
		limits: PauliSumLimits,
	) -> Result<Self, Error> {
		limits.admit(width, &terms, |x| {
			Ok(x.numerator().bit_len().max(x.denominator().bit_len()))
		})?;
		Self::combine(width, terms, limits)
	}

	/// Convert each finite binary64 weight exactly before combining terms.
	/// Both signs of zero represent the rational zero.
	///
	/// # Errors
	/// Rejects nonfinite weights, unequal widths, exceeded limits and allocation failure.
	pub fn from_f64(
		width: usize,
		terms: Vec<(PauliString, f64)>,
		limits: PauliSumLimits,
	) -> Result<Self, Error> {
		limits.admit(width, &terms, |&x| binary64_bits(x))?;
		let mut exact = Vec::new();
		exact
			.try_reserve_exact(terms.len())
			.map_err(|_| Error::Allocation)?;
		for (p, weight) in terms {
			exact.push((
				p,
				dyadic_from_bits(weight.to_bits()).ok_or(Error::NonFinite)?,
			));
		}
		Self::combine(width, exact, limits)
	}

	fn combine(
		width: usize,
		mut terms: Vec<(PauliString, RBig)>,
		limits: PauliSumLimits,
	) -> Result<Self, Error> {
		terms.retain(|(_, weight)| !weight.is_zero());
		// Resolve ties without rational cross products, so intermediate sizes
		// and admission are independent of input order.
		terms.sort_unstable_by(|(p, a), (q, b)| {
			(p, a.numerator(), a.denominator()).cmp(&(q, b.numerator(), b.denominator()))
		});
		for group in terms.chunk_by_mut(|(a, _), (b, _)| a == b) {
			if let [(_, weight), rest @ ..] = group {
				for (_, addend) in rest {
					*weight = limits.add(weight, addend)?;
				}
			}
		}
		terms.dedup_by(|(a, _), (b, _)| a == b);
		terms.retain(|(_, weight)| !weight.is_zero());
		Ok(Self { width, terms })
	}

	#[must_use]
	pub const fn width(&self) -> usize {
		self.width
	}

	/// Canonical order is I < X < Y < Z, highest qubit first.
	/// A Trotter formula must specify its own term order.
	#[must_use]
	pub fn terms(&self) -> &[(PauliString, RBig)] {
		&self.terms
	}

	/// Return the first pair in canonical order that fails to commute,
	/// or `None` if every pair commutes.
	#[must_use]
	pub fn first_noncommuting_pair(&self) -> Option<(&PauliString, &PauliString)> {
		let mut terms = self.terms.iter();
		while let Some((a, _)) = terms.next() {
			for (b, _) in terms.clone() {
				if !a.commutes_at_same_width(b) {
					return Some((a, b));
				}
			}
		}
		None
	}
}
