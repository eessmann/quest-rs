//! What a pass established for the executable that it actually published.
use super::OptimizerSnapshot;

/// A semantic guarantee independent of target cost and resource admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassClaim {
	/// The input snapshot was returned intact.
	Unchanged,
	/// Guarded algebraic identities preserve the ideal action.
	ExactAlgebra,
	/// An independent replay established ideal equivalence.
	ExactReplayed,
	/// Only the named replacements carry error certificates.
	LocalCertified,
	/// The certified contributions compose through the entire program.
	GlobalCertified,
	/// A binary64 product can change rounding. No error bound is established.
	NumericalRounding,
}

/// An immutable guarantee between two publications of the same representation.
/// Ideal equivalence alone makes no promise of bit-identical execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedClaim {
	input: OptimizerSnapshot,
	output: OptimizerSnapshot,
	kind: PassClaim,
}

impl ScopedClaim {
	#[must_use]
	pub const fn input(&self) -> OptimizerSnapshot {
		self.input
	}

	#[must_use]
	pub const fn output(&self) -> OptimizerSnapshot {
		self.output
	}

	#[must_use]
	pub const fn kind(&self) -> PassClaim {
		self.kind
	}

	pub(crate) const fn unchanged(input: OptimizerSnapshot) -> Self {
		Self {
			input,
			output: input,
			kind: PassClaim::Unchanged,
		}
	}

	/// Fold only contiguous, selected publications. The beam admits global
	/// steps against a single cumulative allowance before composition.
	pub(crate) fn then(self, next: Self) -> crate::Result<Self> {
		use PassClaim::{
			ExactAlgebra, ExactReplayed, GlobalCertified, LocalCertified, NumericalRounding,
			Unchanged,
		};
		if self.output != next.input {
			return Err(crate::Error::InvalidId);
		}
		let kind = match (self.kind, next.kind) {
			(_, Unchanged) => self.kind,
			(Unchanged, kind) => kind,
			(NumericalRounding, _) => return Err(crate::Error::InvalidId),
			(_, NumericalRounding) => NumericalRounding,
			(LocalCertified, _) | (_, LocalCertified) => LocalCertified,
			(GlobalCertified, _) | (_, GlobalCertified) => GlobalCertified,
			(ExactAlgebra, _) | (_, ExactAlgebra) => ExactAlgebra,
			(ExactReplayed, ExactReplayed) => ExactReplayed,
		};
		Ok(self.changed(next.output, kind))
	}

	pub(crate) const fn changed(self, output: OptimizerSnapshot, kind: PassClaim) -> Self {
		Self {
			output,
			kind,
			..self
		}
	}
}
