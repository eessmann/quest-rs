//! Portable artifacts for checked routine publications.
#[cfg(test)]
mod tests;

impl super::FiniteSourceEvidence {
	fn capture(region: &crate::BoundRegion) -> super::Result<Self> {
		Self::encode(region, super::AngleData::target)
	}
}
