//! Exact Pauli operators with qubit zero on the right in text.
//!
//! ```
//! use quest_language::pauli::{Pauli, PauliString, PauliSum, PauliSumLimits};
//!
//! let zx = PauliString::from_pairs(2, [(1, Pauli::Z), (0, Pauli::X)])?;
//! assert_eq!(zx, "ZX".parse()?);
//! let sum = PauliSum::from_f64(
//!     2,
//!     vec![(zx, 0.5), ("II".parse()?, -1.0)],
//!     PauliSumLimits::default(),
//! )?;
//! assert!(sum.first_noncommuting_pair().is_none());
//! # Ok::<(), quest_language::pauli::Error>(())
//! ```

mod string;
mod sum;

pub use string::{Pauli, PauliString};
pub use sum::{PauliSum, PauliSumLimits};

/// Invalid Pauli operator or construction limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
	#[error("invalid Pauli letter {0:?}, expected I, X, Y or Z")]
	Letter(char),
	#[error("qubit {qubit} is outside Pauli string width {width}")]
	Qubit { qubit: usize, width: usize },
	#[error("qubit {0} occurs twice in a Pauli string")]
	Duplicate(usize),
	#[error("expected Pauli width {expected}, found {actual}")]
	Width { expected: usize, actual: usize },
	#[error("too many Pauli terms")]
	TermLimit,
	#[error("Pauli coefficient exceeds the bit limit")]
	CoefficientLimit,
	#[error("nonfinite Pauli coefficient")]
	NonFinite,
	#[error("cannot allocate Pauli operator")]
	Allocation,
}
