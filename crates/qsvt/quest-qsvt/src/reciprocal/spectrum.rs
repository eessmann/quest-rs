use crate::{Error, Result};
use std::sync::Arc;

/// Provenance is retained; a caller premise is not upgraded to a certificate.
#[derive(Clone, Debug)]
pub enum SpectralEvidence {
	/// Independently derived bound (the derivation is identified, not re-proved here).
	Analytic { description: String },
	/// Bounded small-reference singular value calculation, including its size.
	DenseReference {
		dimension: usize,
		description: String,
	},
	/// Explicit external premise, requiring independent validation by the caller.
	CallerPremise { description: String },
}
/// Physical singular-value bounds on the admitted nonzero spectral subspace.
#[derive(Clone, Debug)]
pub struct SpectralBounds {
	pub(super) lower: f64,
	pub(super) upper: f64,
	evidence: Arc<SpectralEvidence>,
}
impl SpectralBounds {
	/// # Errors
	/// Rejects a nonpositive, nonfinite or reversed interval, and empty provenance.
	pub fn new(lower: f64, upper: f64, evidence: SpectralEvidence) -> Result<Self> {
		let description = match &evidence {
			SpectralEvidence::Analytic { description }
			| SpectralEvidence::DenseReference { description, .. }
			| SpectralEvidence::CallerPremise { description } => description,
		};
		if !lower.is_finite()
			|| !upper.is_finite()
			|| lower <= 0.0
			|| upper < lower
			|| description.trim().is_empty()
		{
			return Err(Error::Encoding(
				"finite positive spectral interval and evidence required",
			));
		}
		Ok(Self {
			lower,
			upper,
			evidence: Arc::new(evidence),
		})
	}
	#[must_use]
	pub const fn lower(&self) -> f64 {
		self.lower
	}
	#[must_use]
	pub const fn upper(&self) -> f64 {
		self.upper
	}
	#[must_use]
	pub fn evidence(&self) -> &SpectralEvidence {
		&self.evidence
	}
	/// Retained immutable provenance capacity and scalar wrapper metadata.
	/// # Errors
	/// Rejects byte-count overflow; allocator bookkeeping is excluded.
	pub fn retained_bytes(&self) -> Result<usize> {
		let description = match &*self.evidence {
			SpectralEvidence::Analytic { description }
			| SpectralEvidence::DenseReference { description, .. }
			| SpectralEvidence::CallerPremise { description } => description,
		};
		description
			.capacity()
			.checked_add(size_of::<SpectralEvidence>())
			.and_then(|n| n.checked_add(size_of::<Self>()))
			.ok_or(Error::Budget("spectral provenance storage"))
	}
}
