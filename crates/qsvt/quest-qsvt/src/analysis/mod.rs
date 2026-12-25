#![doc = include_str!("../../docs/analysis.md")]
mod bounds;
mod diagnostics;
mod premises;
mod report;

pub use bounds::{BlockEncodingBound, EncodingBoundBuilder};
pub use diagnostics::{
	DiagnosticBuilder, DiagnosticMethod, EmpiricalEvidence, MissingReference, Reference,
	ReferenceParity, SuppliedReference,
};
pub use premises::{PhaseResponsePremise, PremiseBuilder, StandardPremises};
pub use report::{AnalysisBuilder, ErrorBudget, NumericalObservations, Status, TransformReport};

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
	#[error(transparent)]
	Model(#[from] crate::Error),
	#[error(transparent)]
	Numerics(#[from] quest_numerics::Error),
	#[error("invalid analytical input: {0}")]
	Input(&'static str),
	#[error("analysis resource limit: {0}")]
	Budget(&'static str),
	#[error("numerical singular value decomposition did not converge")]
	Svd,
}
/// A named caller assertion, not a verifier-produced proof.
#[derive(Debug, Clone)]
pub struct Assumption(String);
impl Assumption {
	/// # Errors
	/// Requires a nonempty explanation of at most 4096 bytes.
	pub fn stated(description: impl Into<String>) -> Result<Self> {
		let description = description.into();
		if description.trim().is_empty() || description.len() > 4096 {
			return Err(Error::Input("assumption description"));
		}
		Ok(Self(description))
	}
	#[must_use]
	pub fn description(&self) -> &str {
		&self.0
	}
}
pub struct Missing;
pub struct Supplied<T>(T);

pub(super) fn nonnegative(value: f64) -> Result<quest_numerics::Interval> {
	if value < 0.0 || !value.is_finite() {
		return Err(Error::Input("nonnegative finite bound"));
	}
	Ok(quest_numerics::Interval::point(value)?)
}
