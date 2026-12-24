//! Independently certified projector-phase transform recipes.
use super::builder::{SuppliedEncoding, TransformBuilder, checked_layout};
use super::{Route, ValidatedTransform, routes};
use crate::{Result, encoding::Missing};

/// Builder state holding independently certified, already converted projector phases.
#[derive(Debug)]
pub struct CertifiedStandardRecipe(
	pub(super) std::sync::Arc<quest_qsp::certification::CertifiedProjectorPhases>,
);

impl<E> TransformBuilder<E, Missing> {
	/// Use the actual converted payload certified against its original real polynomial.
	/// This factory retains the immutable evidence and emits its readout angle unchanged.
	#[must_use]
	pub fn certified_standard(
		self,
		certificate: quest_qsp::certification::CertifiedProjectorPhases,
	) -> TransformBuilder<E, CertifiedStandardRecipe> {
		TransformBuilder {
			encoding: self.encoding,
			recipe: CertifiedStandardRecipe(std::sync::Arc::new(certificate)),
			layout: self.layout,
		}
	}
}

impl TransformBuilder<SuppliedEncoding, CertifiedStandardRecipe> {
	/// # Errors
	/// Rejects invalid operand layouts or numerical construction resources.
	pub fn build(self) -> Result<ValidatedTransform> {
		let encoding = self.encoding.0;
		let layout = checked_layout(self.layout, &encoding, Route::Standard)?;
		let certificate = self.recipe.0;
		let mut result = routes::standard_projector(
			encoding,
			certificate.values(),
			certificate.readout_phase(),
			"reflection-signal-real-readout",
			0.0,
			layout,
		)?;
		result.projector_certificate = Some(certificate);
		Ok(result)
	}
}
