use super::Error;
use std::{cmp::Reverse, fmt, str::FromStr};

/// A letter in a Pauli string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pauli {
	I,
	X,
	Y,
	Z,
}

impl Pauli {
	const fn product(self, other: Self) -> (u8, Self) {
		use Pauli::{I, X, Y, Z};
		match (self, other) {
			(I, p) | (p, I) => (0, p),
			(X, X) | (Y, Y) | (Z, Z) => (0, I),
			(X, Y) => (1, Z),
			(Y, Z) => (1, X),
			(Z, X) => (1, Y),
			(Y, X) => (3, Z),
			(Z, Y) => (3, X),
			(X, Z) => (3, Y),
		}
	}
}

/// One letter per qubit, without a sign or phase. The empty string is the scalar one.
///
/// Text starts at the highest qubit. For example, `ZX` acts with Z on qubit 1
/// and X on qubit 0. Width counts all letters, including leading identities.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PauliString {
	width: usize,
	// Descending qubits, omitting I. At the highest differing position,
	// a present letter sorts after an implicit I, as in the full text.
	letters: Vec<(usize, Pauli)>,
}

impl PauliString {
	/// Set the listed qubits, leaving all other positions at I.
	///
	/// # Errors
	/// Rejects repeated or out-of-range qubits and allocation failure.
	pub fn from_pairs(
		width: usize,
		pairs: impl IntoIterator<Item = (usize, Pauli)>,
	) -> Result<Self, Error> {
		let mut letters = Vec::new();
		let mut pairs = pairs.into_iter();
		for (qubit, letter) in pairs.by_ref().take(width) {
			if qubit >= width {
				return Err(Error::Qubit { qubit, width });
			}
			letters.try_reserve(1).map_err(|_| Error::Allocation)?;
			letters.push((qubit, letter));
		}
		letters.sort_unstable_by_key(|&(q, _)| Reverse(q));
		for &[a, b] in letters.array_windows() {
			if a.0 == b.0 {
				return Err(Error::Duplicate(a.0));
			}
		}
		// With every qubit already present, one more pair is enough
		// to identify the error even for an infinite iterator.
		if letters.len() == width
			&& let Some((qubit, _)) = pairs.next()
		{
			return Err(if qubit < width {
				Error::Duplicate(qubit)
			} else {
				Error::Qubit { qubit, width }
			});
		}
		letters.retain(|&(_, p)| p != Pauli::I);
		Ok(Self { width, letters })
	}

	#[must_use]
	pub const fn width(&self) -> usize {
		self.width
	}

	/// Returns the letter at a qubit, or `None` outside the string.
	#[must_use]
	pub fn letter(&self, qubit: usize) -> Option<Pauli> {
		(qubit < self.width).then(|| {
			self.letters
				.binary_search_by_key(&Reverse(qubit), |&(q, _)| Reverse(q))
				.ok()
				.and_then(|i| self.letters.get(i))
				.map_or(Pauli::I, |&(_, p)| p)
		})
	}

	/// Multiply in the order `self * other`. The result `(k, p)` means
	/// `i^k * p`, with k in 0..=3.
	///
	/// # Errors
	/// Rejects unequal widths and allocation failure.
	pub fn product(&self, other: &Self) -> Result<(u8, Self), Error> {
		other.ensure_width(self.width)?;
		let mut power = 0u8;
		let mut letters = Vec::new();
		for (q, a, b) in self.pairs(other) {
			let (phase, p) = a.product(b);
			power = power.wrapping_add(phase) & 3;
			if p != Pauli::I {
				letters.try_reserve(1).map_err(|_| Error::Allocation)?;
				letters.push((q, p));
			}
		}
		Ok((
			power,
			Self {
				width: self.width,
				letters,
			},
		))
	}

	/// Two strings commute when an even number of positions anticommute.
	///
	/// # Errors
	/// Rejects unequal widths.
	pub fn commutes_with(&self, other: &Self) -> Result<bool, Error> {
		other.ensure_width(self.width)?;
		Ok(self.commutes_at_same_width(other))
	}

	pub(super) const fn ensure_width(&self, expected: usize) -> Result<(), Error> {
		if self.width != expected {
			return Err(Error::Width {
				expected,
				actual: self.width,
			});
		}
		Ok(())
	}

	pub(super) fn commutes_at_same_width(&self, other: &Self) -> bool {
		self.pairs(other)
			.filter(|&(_, a, b)| a != Pauli::I && b != Pauli::I && a != b)
			.count()
			.is_multiple_of(2)
	}

	// Visit the union of non-identity positions without walking a wide register.
	fn pairs(&self, other: &Self) -> impl Iterator<Item = (usize, Pauli, Pauli)> {
		let mut left = self.letters.iter().copied().peekable();
		let mut right = other.letters.iter().copied().peekable();
		std::iter::from_fn(move || {
			let q = left.peek().max(right.peek())?.0;
			let a = left.next_if(|&(i, _)| i == q).map_or(Pauli::I, |(_, p)| p);
			let b = right.next_if(|&(i, _)| i == q).map_or(Pauli::I, |(_, p)| p);
			Some((q, a, b))
		})
	}
}

impl FromStr for PauliString {
	type Err = Error;

	fn from_str(text: &str) -> Result<Self, Error> {
		let width = text.len();
		let mut letters = Vec::new();
		for (qubit, letter) in (0..width).rev().zip(text.chars()) {
			let pauli = match letter {
				'I' => continue,
				'X' => Pauli::X,
				'Y' => Pauli::Y,
				'Z' => Pauli::Z,
				c => return Err(Error::Letter(c)),
			};
			letters.try_reserve(1).map_err(|_| Error::Allocation)?;
			letters.push((qubit, pauli));
		}
		Ok(Self { width, letters })
	}
}

impl fmt::Display for PauliString {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let mut letters = self.letters.iter().peekable();
		for q in (0..self.width).rev() {
			let p = letters
				.next_if(|&&(index, _)| index == q)
				.map_or(Pauli::I, |&(_, p)| p);
			write!(f, "{p:?}")?;
		}
		Ok(())
	}
}
