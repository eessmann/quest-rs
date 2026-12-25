use super::{Assumption, Error, Missing, Result, Supplied};
use crate::transform::{Route, ValidatedTransform};
use quest_numerics::Interval;

/// Theorem premises refer to one exact, immutable transform object.
///
/// This includes its actual frozen phase conversions and extraction convention.
/// No unrelated phase sequence or upstream synthesis certificate can be attached.
/// All three mathematical premise groups must be supplied:
/// ```compile_fail
/// # fn f(t: &quest_qsvt::transform::ValidatedTransform) {
/// quest_qsvt::analysis::StandardPremises::for_transform(t).unwrap().build();
/// # }
/// ```
pub struct StandardPremises<'t> {
	pub(super) transform: &'t ValidatedTransform,
	pub(super) assumptions: Vec<Assumption>,
	pub(super) phase_error: Option<Interval>,
}
pub struct PremiseBuilder<'t, S = Missing, L = Missing, C = Missing> {
	transform: &'t ValidatedTransform,
	subspaces: S,
	linkage: L,
	completion: C,
}
impl<'t> StandardPremises<'t> {
	/// # Errors
	/// Generalized routes cannot acquire the standard theorem premise type.
	pub fn for_transform(transform: &'t ValidatedTransform) -> Result<PremiseBuilder<'t>> {
		if transform.route() != Route::Standard {
			return Err(Error::Input("standard theorem requires the standard route"));
		}
		Ok(PremiseBuilder {
			transform,
			subspaces: Missing,
			linkage: Missing,
			completion: Missing,
		})
	}
	#[must_use]
	pub fn assumptions(&self) -> &[Assumption] {
		&self.assumptions
	}
}
impl<'t, L, C> PremiseBuilder<'t, Missing, L, C> {
	/// Assert exact unitary/projected-isometry semantics of the source and the
	/// standard route's extraction, including applicability of the supplied source
	/// encoding bound to this transform. Numerical residuals are insufficient.
	#[must_use]
	pub fn assume_projected_unitary_subspaces(
		self,
		value: Assumption,
	) -> PremiseBuilder<'t, Supplied<Assumption>, L, C> {
		PremiseBuilder {
			transform: self.transform,
			subspaces: Supplied(value),
			linkage: self.linkage,
			completion: self.completion,
		}
	}
}
/// A response premise produced by explicit assumption or transform-bound certification.
/// Its fields are private so evidence cannot be rebound by callers.
pub struct PhaseResponsePremise {
	assumption: Option<Assumption>,
	error: Option<Interval>,
}
impl<'t, S, C> PremiseBuilder<'t, S, Missing, C> {
	/// Establish actual-phase linkage using only the certificate retained by this transform.
	/// The certified uniform error is added automatically to the final bound.
	/// # Errors
	/// Imported or uncertified sequences cannot supply this evidence.
	#[cfg(feature = "certification")]
	pub fn certified_actual_phase_response(
		self,
	) -> Result<PremiseBuilder<'t, S, Supplied<PhaseResponsePremise>, C>> {
		let certificate = self.transform.projector_certificate().ok_or(Error::Input(
			"transform has no certificate for its converted phase payload",
		))?;
		let error = Interval::new(0.0, certificate.response_bound().upper_f64())?;
		Ok(PremiseBuilder {
			transform: self.transform,
			subspaces: self.subspaces,
			linkage: Supplied(PhaseResponsePremise {
				assumption: None,
				error: Some(error),
			}),
			completion: self.completion,
		})
	}

	/// Assert that the actual frozen phases, including convention conversion,
	/// extract the claimed degree-matching polynomial response for this transform.
	/// A certificate for phases before a rounded conversion does not establish it.
	#[must_use]
	pub fn assume_actual_phase_response(
		self,
		value: Assumption,
	) -> PremiseBuilder<'t, S, Supplied<PhaseResponsePremise>, C> {
		PremiseBuilder {
			transform: self.transform,
			subspaces: self.subspaces,
			linkage: Supplied(PhaseResponsePremise {
				assumption: Some(value),
				error: None,
			}),
			completion: self.completion,
		}
	}
}
impl<'t, S, L> PremiseBuilder<'t, S, L, Missing> {
	/// Assert the required degree parity, contractive polynomial on [-1,1], and
	/// QSP completion hypotheses of Gilyén et al.'s standard robustness lemma.
	#[must_use]
	pub fn assume_parity_and_completion(
		self,
		value: Assumption,
	) -> PremiseBuilder<'t, S, L, Supplied<Assumption>> {
		PremiseBuilder {
			transform: self.transform,
			subspaces: self.subspaces,
			linkage: self.linkage,
			completion: Supplied(value),
		}
	}
}
impl<'t>
	PremiseBuilder<'t, Supplied<Assumption>, Supplied<PhaseResponsePremise>, Supplied<Assumption>>
{
	#[must_use]
	pub fn build(self) -> StandardPremises<'t> {
		let mut assumptions = vec![self.subspaces.0, self.completion.0];
		if let Some(assumption) = self.linkage.0.assumption {
			assumptions.push(assumption);
		}
		StandardPremises {
			transform: self.transform,
			assumptions,
			phase_error: self.linkage.0.error,
		}
	}
}
