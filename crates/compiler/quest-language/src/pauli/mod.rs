//! Exact Pauli operators with qubit zero on the right in text.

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
