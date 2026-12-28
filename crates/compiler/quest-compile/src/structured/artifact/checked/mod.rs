//! Portable artifacts for checked routine publications.
#[cfg(test)]
mod tests;

impl super::FiniteSourceEvidence {
	fn capture(region: &crate::BoundRegion) -> super::Result<Self> {
		Self::encode(region, super::AngleData::target)
	}
}
use super::{ArtifactError, ArtifactLimits, CompileLimits, Result, invalid};

mod proof;
struct Budget(CompileLimits);

impl Budget {
	fn work(&mut self, count: usize) -> Result<()> {
		self.0.nodes = self
			.0
			.nodes
			.checked_sub(count)
			.ok_or(ArtifactError::Budget)?;
		Ok(())
	}
}
