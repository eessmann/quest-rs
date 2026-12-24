//! Checked numerical unitary evidence and admission records.

/// Immutable provenance of bounded per-operator Gram/Frobenius validation.
/// Only `NumericalOperator::admit_unitary` can attach this evidence to storage.
#[derive(Debug, Clone, Copy)]
pub struct UnitaryEvidence {
	residual: f64,
	tolerance: f64,
}
impl UnitaryEvidence {
	pub(super) const fn new(residual: f64, tolerance: f64) -> Self {
		Self {
			residual,
			tolerance,
		}
	}
	#[must_use]
	pub const fn residual(self) -> f64 {
		self.residual
	}
	#[must_use]
	pub const fn tolerance(self) -> f64 {
		self.tolerance
	}
}

#[derive(Debug, Clone, Copy)]
pub struct UnitaryAdmission {
	pub residual: f64,
	pub tolerance: f64,
}
