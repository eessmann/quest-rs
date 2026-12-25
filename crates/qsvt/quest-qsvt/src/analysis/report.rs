use super::{
	Assumption, BlockEncodingBound, Error, Missing, Result, StandardPremises, Supplied, nonnegative,
};
use crate::transform::ValidatedTransform;
use quest_numerics::Interval;

/// Finite caller-supplied absolute contributions to a final operator-norm bound.
#[derive(Debug, Clone)]
pub struct ErrorBudget {
	approximation: Interval,
	synthesis: Interval,
	execution: Interval,
	premise: Assumption,
}
impl ErrorBudget {
	#[must_use]
	pub const fn approximation(&self) -> Interval {
		self.approximation
	}
	#[must_use]
	pub const fn synthesis(&self) -> Interval {
		self.synthesis
	}
	#[must_use]
	pub const fn execution(&self) -> Interval {
		self.execution
	}

	/// # Errors
	/// Rejects negative or nonfinite terms. Their claimed meaning remains an assumption.
	pub fn stated(
		approximation: f64,
		synthesis: f64,
		execution: f64,
		premise: Assumption,
	) -> Result<Self> {
		Ok(Self {
			approximation: nonnegative(approximation)?,
			synthesis: nonnegative(synthesis)?,
			execution: nonnegative(execution)?,
			premise,
		})
	}
	/// # Errors
	/// Rejects overflowing arithmetic.
	pub fn total(&self) -> Result<Interval> {
		Ok(self
			.approximation
			.checked_add(self.synthesis)?
			.checked_add(self.execution)?)
	}
	#[must_use]
	pub const fn assumption(&self) -> &Assumption {
		&self.premise
	}
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
	ConditionalOnExplicitPremises,
	Uncertified,
}
/// Finite calculations recorded during construction, with no exact privileges.
/// ```compile_fail
/// # fn f(t: &quest_qsvt::transform::ValidatedTransform) {
/// t.analysis().standard_premises(t.evidence());
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct NumericalObservations {
	unitarity: Option<f64>,
	left_isometry: f64,
	right_isometry: f64,
	phase_conversion: f64,
}
impl NumericalObservations {
	#[must_use]
	pub const fn unitarity_residual(self) -> Option<f64> {
		self.unitarity
	}
	#[must_use]
	pub const fn left_isometry_residual(self) -> f64 {
		self.left_isometry
	}
	#[must_use]
	pub const fn right_isometry_residual(self) -> f64 {
		self.right_isometry
	}
	#[must_use]
	pub const fn phase_conversion_estimate(self) -> f64 {
		self.phase_conversion
	}
}
/// A borrowed analytical report is never a certificate of the evaluated circuit.
pub struct TransformReport<'t> {
	transform: &'t ValidatedTransform,
	status: Status,
	robustness: Option<Interval>,
	telescoping: Option<Interval>,
	total: Option<Interval>,
	encoding: BlockEncodingBound,
	premises: Vec<Assumption>,
	budget: Option<ErrorBudget>,
}
impl TransformReport<'_> {
	#[must_use]
	pub const fn observations(&self) -> NumericalObservations {
		let encoding = self.transform.encoding();
		NumericalObservations {
			unitarity: match encoding.unitarity_evidence() {
				crate::encoding::OracleUnitarityEvidence::Measured { residual } => Some(*residual),
				crate::encoding::OracleUnitarityEvidence::Assumed(_) => None,
			},
			left_isometry: encoding.left().construction_residual(),
			right_isometry: encoding.right().construction_residual(),
			phase_conversion: self.transform.evidence().phase_conversion_roundoff_estimate,
		}
	}

	#[must_use]
	pub const fn transform(&self) -> &ValidatedTransform {
		self.transform
	}
	#[must_use]
	pub const fn status(&self) -> Status {
		self.status
	}
	#[must_use]
	pub const fn robustness(&self) -> Option<Interval> {
		self.robustness
	}
	#[must_use]
	pub const fn oracle_telescoping(&self) -> Option<Interval> {
		self.telescoping
	}
	#[must_use]
	pub const fn total(&self) -> Option<Interval> {
		self.total
	}
	#[must_use]
	pub const fn encoding(&self) -> &BlockEncodingBound {
		&self.encoding
	}
	#[must_use]
	pub fn theorem_assumptions(&self) -> &[Assumption] {
		&self.premises
	}
	#[must_use]
	pub const fn budget(&self) -> Option<&ErrorBudget> {
		self.budget.as_ref()
	}
}
/// Required bound and standard-premise states prevent accidental theorem reports.
/// ```compile_fail
/// # fn f(t: &quest_qsvt::transform::ValidatedTransform) {
/// t.analysis().build();
/// # }
/// ```
pub struct AnalysisBuilder<'t, E = Missing, P = Missing> {
	transform: &'t ValidatedTransform,
	encoding: E,
	premises: P,
	budget: Option<ErrorBudget>,
}
impl ValidatedTransform {
	/// Start a report requiring an explicit source bound and, for standard
	/// conditional certification, premises linked to this exact transform.
	#[must_use]
	pub const fn analysis(&self) -> AnalysisBuilder<'_> {
		AnalysisBuilder {
			transform: self,
			encoding: Missing,
			premises: Missing,
			budget: None,
		}
	}
}
impl<'t, P> AnalysisBuilder<'t, Missing, P> {
	/// # Errors
	/// Requires an exactly matching normalization, rejecting a merely enclosed rounded product.
	pub fn encoding_bound(
		self,
		bound: BlockEncodingBound,
	) -> Result<AnalysisBuilder<'t, Supplied<BlockEncodingBound>, P>> {
		let alpha = self.transform.normalization().get();
		if bound.alpha.lower().to_bits() != alpha.to_bits()
			|| bound.alpha.upper().to_bits() != alpha.to_bits()
		{
			return Err(Error::Input(
				"normalization is not the exact transform normalization",
			));
		}
		Ok(AnalysisBuilder {
			transform: self.transform,
			encoding: Supplied(bound),
			premises: self.premises,
			budget: self.budget,
		})
	}
}
impl<'t, E> AnalysisBuilder<'t, E, Missing> {
	/// # Errors
	/// Rejects premises borrowed from another transform, including a clone with changed phases.
	pub fn standard_premises(
		self,
		premises: StandardPremises<'t>,
	) -> Result<AnalysisBuilder<'t, E, StandardPremises<'t>>> {
		if !std::ptr::eq(self.transform, premises.transform) {
			return Err(Error::Input(
				"theorem premises belong to another frozen transform",
			));
		}
		Ok(AnalysisBuilder {
			transform: self.transform,
			encoding: self.encoding,
			premises,
			budget: self.budget,
		})
	}
}
impl<E, P> AnalysisBuilder<'_, E, P> {
	#[must_use]
	pub fn budget(mut self, budget: ErrorBudget) -> Self {
		self.budget = Some(budget);
		self
	}
}
impl<'t> AnalysisBuilder<'t, Supplied<BlockEncodingBound>, Missing> {
	/// Keep generalized or missing-premise reports explicitly uncertified.
	/// # Errors
	/// Rejects overflowing query telescoping arithmetic.
	pub fn uncertified(self) -> Result<TransformReport<'t>> {
		let telescoping = telescope(self.transform, &self.encoding.0)?;
		Ok(TransformReport {
			transform: self.transform,
			status: Status::Uncertified,
			robustness: None,
			telescoping,
			total: None,
			encoding: self.encoding.0,
			premises: Vec::new(),
			budget: self.budget,
		})
	}
}
impl<'t> AnalysisBuilder<'t, Supplied<BlockEncodingBound>, StandardPremises<'t>> {
	/// Enclose 4*d*sqrt(epsilon/alpha), physical-source-query telescoping, and
	/// explicitly supplied budgets. The result is conditional on all named premises.
	/// # Errors
	/// Rejects unbounded arithmetic or a degree that cannot be represented exactly.
	pub fn build(self) -> Result<TransformReport<'t>> {
		let robustness = Interval::point(4.0)?
			.checked_mul(integer(self.transform.degree())?)?
			.checked_mul(self.encoding.0.normalized_error.sqrt()?)?;
		let telescoping = telescope(self.transform, &self.encoding.0)?;
		let mut total = robustness;
		if let Some(phase_error) = self.premises.phase_error {
			total = total.checked_add(phase_error)?;
		}
		if let Some(term) = telescoping {
			total = total.checked_add(term)?;
		}
		if let Some(budget) = &self.budget {
			total = total.checked_add(budget.total()?)?;
		}
		Ok(TransformReport {
			transform: self.transform,
			status: Status::ConditionalOnExplicitPremises,
			robustness: Some(robustness),
			telescoping,
			total: Some(total),
			encoding: self.encoding.0,
			premises: self.premises.assumptions,
			budget: self.budget,
		})
	}
}
fn telescope(
	transform: &ValidatedTransform,
	bound: &BlockEncodingBound,
) -> Result<Option<Interval>> {
	let queries = transform.query_counts();
	let count = queries
		.source_forward
		.checked_add(queries.source_adjoint)
		.ok_or(Error::Input("source query count overflow"))?;
	bound
		.oracle
		.map(|error| Ok(integer(count)?.checked_mul(error)?))
		.transpose()
}
fn integer(value: usize) -> Result<Interval> {
	let value = u32::try_from(value)
		.map_err(|_| Error::Input("exact degree/query arithmetic supports at most u32::MAX"))?;
	Ok(Interval::point(f64::from(value))?)
}
