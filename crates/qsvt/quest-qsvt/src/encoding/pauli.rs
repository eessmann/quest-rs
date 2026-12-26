//! Exact dense decomposition into the Hermitian and skew-Hermitian parts.
use crate::{Complex64, Error, Result};
use faer::MatRef;
use quest_compile::language::{
	pauli::{Pauli, PauliString, PauliSum, PauliSumLimits},
	rational::{RBig, dyadic_from_bits},
};
use std::ops::{Add, Div, Neg, Sub};

/// Worst-case admission for both exact sums, checked before allocation.
#[derive(Debug, Clone, Copy)]
pub struct PauliLimits {
	/// Each sum may contain every string on the register.
	pub sum: PauliSumLimits,
	/// Modeled storage for input, exact working data and both outputs.
	pub max_bytes: usize,
	/// Logical work for the transform and canonicalization.
	pub max_work: usize,
}

impl Default for PauliLimits {
	fn default() -> Self {
		Self {
			sum: PauliSumLimits::default(),
			max_bytes: 67_108_864,
			max_work: 1_073_741_824,
		}
	}
}

/// Exact decomposition A = H + iK after zero padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauliDecomposition {
	dimension: usize,
	h: PauliSum,
	k: PauliSum,
}

impl PauliDecomposition {
	/// Original matrix dimension before padding.
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.dimension
	}

	/// H = (A + A†)/2. Its width counts qubits after padding.
	#[must_use]
	pub const fn h(&self) -> &PauliSum {
		&self.h
	}

	/// K = (A − A†)/(2i). Empty precisely when A is Hermitian.
	#[must_use]
	pub const fn k(&self) -> &PauliSum {
		&self.k
	}

	/// Take ownership of the original dimension and both sums, in order (dimension, H, K).
	#[must_use]
	pub fn into_parts(self) -> (usize, PauliSum, PauliSum) {
		(self.dimension, self.h, self.k)
	}
}

fn admit(dimension: usize, limits: PauliLimits) -> Result<usize> {
	let width =
		usize::try_from(dimension.trailing_zeros()).map_err(|_| Error::Budget("Pauli width"))?;
	let count = dimension
		.checked_mul(dimension)
		.ok_or(Error::Budget("Pauli term count"))?;
	// A binary64 component has magnitude < 2^1024 and is a multiple of
	// 2^-1074. Each signed trace adds at most 2^width such values. Dividing
	// by the dimension only grows the denominator, to at most 2^(1074+width).
	let bits = 2098u64.saturating_add(u64::from(dimension.trailing_zeros()));
	if count > limits.sum.max_terms || bits > limits.sum.max_coefficient_bits {
		return Err(Error::Budget("Pauli sum limits"));
	}

	// Charge two 512-byte integer buffers per rational (each has at most
	// 2162 bits before word rounding and spare capacity), both term vectors,
	// their letters, one transform diagonal and scratch for exact arithmetic.
	let rational = size_of::<RBig>().saturating_add(1024);
	let letters = width
		.max(2)
		.saturating_mul(2)
		.saturating_mul(size_of::<(usize, Pauli)>());
	let term = size_of::<PauliString>()
		.saturating_add(letters)
		.saturating_add(rational);
	let entry = term
		.saturating_mul(2)
		.saturating_add(size_of::<Complex64>());
	let bytes = count
		.checked_mul(entry)
		.and_then(|value| {
			value.checked_add(
				dimension
					.checked_mul(2)?
					.checked_add(32)?
					.checked_mul(rational)?,
			)
		})
		.ok_or(Error::Budget("Pauli storage overflow"))?;
	// Each diagonal takes width transform stages. Sorting both sums takes
	// O(width) comparisons of O(width) letters per coefficient.
	let work = width
		.checked_add(1)
		.and_then(|n| n.checked_mul(n))
		.and_then(|value| value.checked_mul(8))
		.and_then(|value| count.checked_mul(value))
		.ok_or(Error::Budget("Pauli work overflow"))?;
	if bytes > limits.max_bytes || isize::try_from(bytes).is_err() || work > limits.max_work {
		return Err(Error::Budget("Pauli decomposition limits"));
	}
	Ok(width)
}

// For a fixed X mask, the Walsh–Hadamard transform of A[j XOR flip, j]
// sums the diagonal with (-1)^popcount(j & sign) for every Z mask at once.
fn transform(
	matrix: MatRef<'_, Complex64>,
	dimension: usize,
	flip: usize,
) -> Result<Vec<(RBig, RBig)>> {
	let mut diagonal = Vec::new();
	diagonal
		.try_reserve_exact(dimension)
		.map_err(|_| Error::Budget("Pauli diagonal"))?;
	for col in 0..dimension {
		let row = col ^ flip;
		if col >= matrix.ncols() || row >= matrix.nrows() {
			diagonal.push((RBig::ZERO, RBig::ZERO));
			continue;
		}
		let entry = matrix[(row, col)];
		diagonal.push((
			dyadic_from_bits(entry.re.to_bits()).ok_or(Error::NonFinite)?,
			dyadic_from_bits(entry.im.to_bits()).ok_or(Error::NonFinite)?,
		));
	}
	for q in 0..dimension.trailing_zeros() {
		let stride = 1usize << q;
		for chunk in diagonal.chunks_exact_mut(stride.saturating_mul(2)) {
			let (left, right) = chunk.split_at_mut(stride);
			for (a, b) in left.iter_mut().zip(right) {
				let butterfly = |x: &RBig, y: &RBig| (x.add(y), x.sub(y));
				(a.0, b.0) = butterfly(&a.0, &b.0);
				(a.1, b.1) = butterfly(&a.1, &b.1);
			}
		}
	}
	Ok(diagonal)
}

fn string(width: usize, flip: usize, sign: usize) -> Result<PauliString> {
	let letters = (0..width).map(|q| {
		let bit = 1usize << q;
		let letter = match (flip & bit != 0, sign & bit != 0) {
			(false, false) => Pauli::I,
			(true, false) => Pauli::X,
			(true, true) => Pauli::Y,
			(false, true) => Pauli::Z,
		};
		(q, letter)
	});
	PauliString::from_pairs(width, letters).map_err(|_| Error::Budget("Pauli string"))
}

/// Decompose a finite square matrix, including a one-dimensional scalar.
///
/// Pad the bottom and right with zeros to the next power of two. The
/// coefficient of P is Tr(A P) divided by the padded dimension. Both components
/// are computed exactly and only zero weights are omitted.
///
/// # Errors
/// Rejects invalid shape, nonfinite entries and exceeded resource limits.
pub fn decompose_pauli(
	matrix: MatRef<'_, Complex64>,
	limits: PauliLimits,
) -> Result<PauliDecomposition> {
	if matrix.nrows() == 0 || matrix.nrows() != matrix.ncols() {
		return Err(Error::Space(
			"Pauli decomposition requires a nonempty square matrix",
		));
	}
	let dimension = matrix.nrows();
	let padded = dimension
		.checked_next_power_of_two()
		.ok_or(Error::Budget("Pauli padding"))?;
	let width = admit(padded, limits)?;
	for col in 0..dimension {
		for row in 0..dimension {
			let entry = matrix[(row, col)];
			if !entry.re.is_finite() || !entry.im.is_finite() {
				return Err(Error::NonFinite);
			}
		}
	}
	let divisor = RBig::from(padded);
	let (mut h, mut k) = (Vec::new(), Vec::new());
	for flip in 0..padded {
		for (sign, (re, im)) in transform(matrix, padded, flip)?.into_iter().enumerate() {
			// Each Y contributes -i to P[j, j XOR flip] before the sign.
			let (real, imaginary) = match (flip & sign).count_ones() & 3 {
				0 => (re, im),
				1 => (im, re.neg()),
				2 => (re.neg(), im.neg()),
				_ => (im.neg(), re),
			};
			for (terms, weight) in [(&mut h, real), (&mut k, imaginary)] {
				if !weight.is_zero() {
					terms
						.try_reserve(1)
						.map_err(|_| Error::Budget("Pauli terms"))?;
					terms.push((string(width, flip, sign)?, weight.div(&divisor)));
				}
			}
		}
	}
	let sum =
		|terms| PauliSum::new(width, terms, limits.sum).map_err(|_| Error::Budget("Pauli sum"));
	Ok(PauliDecomposition {
		dimension,
		h: sum(h)?,
		k: sum(k)?,
	})
}
