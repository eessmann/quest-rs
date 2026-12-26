use super::{Error, PauliString};
use crate::rational::{RBig, dyadic_from_bits};
use dashu_base::{BitTest, FloatEncoding, Sign};
use dashu_int::UBig;
use std::ops::Add;

/// Bounds on construction of one Pauli sum.
#[derive(Debug, Clone, Copy)]
pub struct PauliSumLimits {
	/// Number of terms supplied, counting duplicates and zeros.
	pub max_terms: usize,
	/// Bit limit for each numerator and denominator before reduction.
	/// Each repeated string is checked at a common denominator, allowing
	/// for a carry from terms of the same sign. This conservative bound
	/// can reject sums that fit only after cancellation or reduction.
	pub max_coefficient_bits: u64,
}

impl PauliSumLimits {
	fn admit<T>(
		self,
		width: usize,
		terms: &mut [(PauliString, T)],
		bits: impl Fn(&T) -> Result<WeightBits, Error>,
		denominator: impl Fn(&T) -> Option<&UBig>,
	) -> Result<(), Error> {
		if terms.len() > self.max_terms {
			return Err(Error::TermLimit);
		}
		for (p, weight) in terms.iter() {
			p.ensure_width(width)?;
			let size = bits(weight)?;
			self.admit_bits(
				size.numerator
					.max(size.shift.saturating_add(size.odd.max(1))),
			)?;
		}
		// Group in place, with equal rational denominators adjacent. The
		// binary64 path needs no denominator key: all odd factors are 1.
		terms.sort_unstable_by(|(p, a), (q, b)| {
			p.cmp(q).then_with(|| denominator(a).cmp(&denominator(b)))
		});
		for group in terms
			.chunk_by(|(p, _), (q, _)| p == q)
			.filter(|g| g.len() > 1)
		{
			// Every intermediate denominator divides this common multiple:
			// the largest power of two times each distinct denominator's
			// odd factor. Count bits without forming any products.
			let (mut shift, mut odd) = (0, 0usize);
			let mut previous = None;
			for (_, weight) in group {
				let size = bits(weight)?;
				shift = shift.max(size.shift);
				let key = denominator(weight);
				if key != previous {
					odd = odd.checked_add(size.odd).ok_or(Error::CoefficientLimit)?;
					previous = key;
				}
			}
			self.admit_bits(shift.saturating_add(odd.max(1)))?;

			// Scale each numerator by all factors except its own. Every
			// partial sum is bounded by the larger of the two sign totals.
			let (mut positive, mut negative) = (Numerator::default(), Numerator::default());
			for (_, weight) in group {
				let size = bits(weight)?;
				if size.numerator != 0 {
					let sign = if size.negative {
						&mut negative
					} else {
						&mut positive
					};
					sign.include(
						size.numerator
							.saturating_add(shift.saturating_sub(size.shift))
							.saturating_add(odd.saturating_sub(size.odd)),
					);
				}
			}
			self.admit_bits(positive.bits().max(negative.bits()))?;
		}
		Ok(())
	}

	fn admit_bits(self, bits: usize) -> Result<(), Error> {
		if u64::try_from(bits).unwrap_or(u64::MAX) > self.max_coefficient_bits {
			return Err(Error::CoefficientLimit);
		}
		Ok(())
	}
}

// Terms of one sign can carry at most ceil(log2(count)) extra bits.
#[derive(Default)]
struct Numerator {
	largest: usize,
	count: usize,
}

impl Numerator {
	fn include(&mut self, bits: usize) {
		self.largest = self.largest.max(bits);
		self.count = self.count.saturating_add(1);
	}

	fn bits(&self) -> usize {
		self.largest
			.saturating_add(self.count.saturating_sub(1).bit_len())
	}
}

// Split the denominator into 2^shift times an odd factor. A unit
// factor needs zero extra product bits, regardless of multiplicity.
#[derive(Default)]
struct WeightBits {
	numerator: usize,
	negative: bool,
	shift: usize,
	odd: usize,
}

impl WeightBits {
	fn rational(value: &RBig) -> Self {
		let shift = value.denominator().trailing_zeros().unwrap_or_default();
		let odd = value.denominator().bit_len().saturating_sub(shift);
		Self {
			numerator: value.numerator().bit_len(),
			negative: value.numerator().sign() == Sign::Negative,
			shift,
			odd: if odd == 1 { 0 } else { odd },
		}
	}

	fn binary64(value: f64) -> Result<Self, Error> {
		let (mantissa, exponent) = value.decode().map_err(|_| Error::NonFinite)?;
		if mantissa == 0 {
			return Ok(Self::default());
		}
		let shift = usize::from(exponent.unsigned_abs());
		let zeros =
			usize::try_from(mantissa.trailing_zeros()).map_err(|_| Error::CoefficientLimit)?;
		let (numerator, shift) = if exponent >= 0 {
			(mantissa.bit_len().saturating_add(shift), 0)
		} else {
			(
				mantissa.bit_len().saturating_sub(zeros.min(shift)),
				shift.saturating_sub(zeros),
			)
		};
		Ok(Self {
			numerator,
			negative: mantissa < 0,
			shift,
			odd: 0,
		})
	}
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
		mut terms: Vec<(PauliString, RBig)>,
		limits: PauliSumLimits,
	) -> Result<Self, Error> {
		limits.admit(
			width,
			&mut terms,
			|x| Ok(WeightBits::rational(x)),
			|x| Some(x.denominator()),
		)?;
		Ok(Self::combine(width, terms))
	}

	/// Convert each finite binary64 weight exactly before combining terms.
	/// Both signs of zero represent the rational zero.
	///
	/// # Errors
	/// Rejects nonfinite weights, unequal widths, exceeded limits and allocation failure.
	pub fn from_f64(
		width: usize,
		mut terms: Vec<(PauliString, f64)>,
		limits: PauliSumLimits,
	) -> Result<Self, Error> {
		limits.admit(width, &mut terms, |&x| WeightBits::binary64(x), |_| None)?;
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
		Ok(Self::combine(width, exact))
	}

	fn combine(width: usize, mut terms: Vec<(PauliString, RBig)>) -> Self {
		terms.retain(|(_, weight)| !weight.is_zero());
		for group in terms.chunk_by_mut(|(a, _), (b, _)| a == b) {
			if let [(_, weight), rest @ ..] = group {
				for (_, addend) in rest {
					*weight = (&*weight).add(&*addend);
				}
			}
		}
		terms.dedup_by(|(a, _), (b, _)| a == b);
		terms.retain(|(_, weight)| !weight.is_zero());
		Self { width, terms }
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
