//! Angle parameter identities and error types.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
/// A parameter allocated by its finite program. Its index is read-only.
/// ```compile_fail,E0616
/// fn forge(mut id: quest_language::ParameterId) { id.index = 1; }
/// ```
pub struct ParameterId {
	pub(crate) owner: u64,
	pub(crate) index: usize,
}
impl ParameterId {
	#[must_use]
	pub const fn owner(self) -> u64 {
		self.owner
	}
	#[must_use]
	pub const fn index(self) -> usize {
		self.index
	}
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("identifier does not belong to this program, or is out of bounds")]
	InvalidId,
	#[error("invalid finite numerical value")]
	NonFinite,
	#[error("rational angle denominator must be nonzero")]
	ZeroDenominator,
	#[error("exact symbolic angle rejected: {0}")]
	Symbolic(#[from] crate::symbolic::Error),
	#[error("resource budget exceeded: {0}")]
	Budget(&'static str),
	#[error("parameter bindings must be complete, unique, finite, and program-owned")]
	Binding,
	#[error("unsupported capability: {0}")]
	Unsupported(&'static str),
}
pub type Result<T> = std::result::Result<T, Error>;
