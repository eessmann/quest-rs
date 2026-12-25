//! Exact multivariate polynomial ODE terms, compilation and evaluation.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Bounded coefficient indices and finite checked numerical formulas"
)]

use crate::CfdError;
use quest_mathcore::{
	RBig,
	exact::Symbol,
	multivariate::{PolynomialKernel, PolynomialLimits, SparsePolynomial},
};
use quest_numerics::{
	Interval,
	arithmetic::{F64Backend, Interval64Backend},
};
use std::collections::BTreeMap;

/// One canonical state monomial with a prepared polynomial-in-time coefficient.
#[derive(Clone, Debug)]
pub struct CoefficientTerm {
	/// Equation index in the complete physical chart.
	pub row: usize,
	/// State exponents; every physical coordinate is represented.
	pub powers: Vec<u32>,
	pub(super) symbolic: SparsePolynomial,
	pub(super) kernel: PolynomialKernel<f64>,
	pub(super) enclosure: PolynomialKernel<Interval>,
}
impl CoefficientTerm {
	/// Evaluate the prepared coefficient, with optional time in the final symbol slot.
	/// # Errors
	/// Rejects nonfinite time or numerical overflow.
	pub fn value(&self, time: f64) -> Result<f64, CfdError> {
		let mut inputs = vec![0.; self.symbolic.symbols().len()];
		if inputs.len() > self.powers.len()
			&& let Some(last) = inputs.last_mut()
		{
			*last = time;
		}
		if !time.is_finite() {
			return Err(CfdError::InvalidInput("nonfinite polynomial time"));
		}
		Ok(self.kernel.evaluate(&mut F64Backend, &inputs)?)
	}
	/// Exact coefficient polynomial with zero state exponents.
	#[must_use]
	pub const fn symbolic(&self) -> &SparsePolynomial {
		&self.symbolic
	}
	pub(crate) fn enclosure(&self, horizon: f64) -> Result<Interval, CfdError> {
		let mut inputs = vec![Interval::point(0.)?; self.symbolic.symbols().len()];
		if inputs.len() > self.powers.len()
			&& let Some(last) = inputs.last_mut()
		{
			*last = Interval::new(0., horizon)?;
		}
		Ok(self.enclosure.evaluate(&mut Interval64Backend, &inputs)?)
	}
}

/// All physical equations `F0(t)+F1(t)a+F2(t)(a tensor a)`, with no coordinate reduction.
#[derive(Clone, Debug)]
pub struct PolynomialOde {
	pub(super) dimension: usize,
	pub(super) components: Vec<SparsePolynomial>,
	pub(super) kernels: Vec<PolynomialKernel<f64>>,
	pub(super) derivatives: Vec<(usize, usize, PolynomialKernel<f64>)>,
	pub(super) coefficients: Vec<CoefficientTerm>,
	pub(super) limits: PolynomialLimits,
	pub(super) retained_bytes: usize,
}
impl PolynomialOde {
	/// Import exact polynomials; symbols are all state coordinates followed optionally by time.
	/// # Errors
	/// Rejects incompatible scopes, nonquadratic state dependence and aggregate budgets.
	#[allow(
		clippy::too_many_lines,
		reason = "Admission, exact grouping and lowering form one auditable constructor"
	)]
	pub fn from_polynomials(
		components: Vec<SparsePolynomial>,
		dimension: usize,
		limits: PolynomialLimits,
	) -> Result<Self, CfdError> {
		if dimension == 0 || components.len() != dimension {
			return Err(CfdError::InvalidInput(
				"complete polynomial ODE requires one equation per coordinate",
			));
		}
		let symbols = components[0].symbols();
		if !(symbols.len() == dimension
			|| symbols.len()
				== dimension
					.checked_add(1)
					.ok_or(CfdError::InvalidInput("polynomial dimension overflow"))?)
			|| components.iter().any(|p| p.symbols() != symbols)
		{
			return Err(CfdError::InvalidInput(
				"incompatible polynomial state/time symbols",
			));
		}
		let mut input_bytes = components
			.capacity()
			.checked_mul(size_of::<SparsePolynomial>())
			.ok_or(CfdError::InvalidInput(
				"polynomial equation capacity overflow",
			))?;
		let mut work = 0usize;
		let mut term_count = 0usize;
		for p in &components {
			input_bytes = input_bytes
				.checked_add(p.retained_bytes()?)
				.ok_or(CfdError::InvalidInput("polynomial storage overflow"))?;
			work = work
				.checked_add(p.logical_work())
				.ok_or(CfdError::InvalidInput("polynomial work overflow"))?;
			term_count = term_count
				.checked_add(p.terms().count())
				.ok_or(CfdError::InvalidInput("polynomial term count overflow"))?;
			for (powers, _) in p.terms() {
				if powers[..dimension]
					.iter()
					.try_fold(0_u32, |a, b| a.checked_add(*b))
					.is_none_or(|d| d > 2)
				{
					return Err(CfdError::Unsupported(
						"physical polynomial extraction requires state degree at most two".into(),
					));
				}
			}
		}
		// Before grouping or lowering: exact coefficient copies, two numerical backends,
		// scope vectors per coefficient/derivative, and transient construction containers.
		let retained_bytes = input_bytes
			.checked_mul(16)
			.and_then(|n| {
				n.checked_add(
					term_count.checked_mul(symbols.len().checked_mul(128)?.checked_add(1024)?)?,
				)
			})
			.and_then(|n| n.checked_add(dimension.checked_mul(512)?))
			.ok_or(CfdError::InvalidInput(
				"polynomial aggregate storage overflow",
			))?;
		let work = work
			.checked_mul(
				dimension
					.checked_add(4)
					.ok_or(CfdError::InvalidInput("polynomial work overflow"))?,
			)
			.and_then(|n| {
				n.checked_add(
					term_count
						.checked_mul(symbols.len().checked_add(8)?)?
						.checked_mul(8)?,
				)
			})
			.ok_or(CfdError::InvalidInput("polynomial aggregate work overflow"))?;
		if symbols.len() > limits.max_variables
			|| term_count > limits.max_terms
			|| retained_bytes > limits.max_bytes
			|| work > limits.max_work
		{
			return Err(CfdError::InvalidInput(
				"complete polynomial ODE exceeds aggregate budget",
			));
		}
		let mut coefficients = Vec::new();
		let mut kernels = Vec::new();
		let mut derivatives = Vec::new();
		for (row, p) in components.iter().enumerate() {
			let mut grouped: BTreeMap<Vec<u32>, Vec<(Vec<u32>, RBig)>> = BTreeMap::new();
			for (powers, value) in p.terms() {
				let degree = powers[..dimension]
					.iter()
					.try_fold(0_u32, |a, b| a.checked_add(*b))
					.ok_or(CfdError::InvalidInput("polynomial degree overflow"))?;
				if degree > 2 {
					return Err(CfdError::Unsupported(
						"physical polynomial extraction requires state degree at most two".into(),
					));
				}
				let mut time_powers = vec![0; symbols.len()];
				if symbols.len() > dimension {
					time_powers[dimension] = powers[dimension];
				}
				grouped
					.entry(powers[..dimension].to_vec())
					.or_default()
					.push((time_powers, value.clone()));
			}
			for (powers, terms) in grouped {
				let symbolic = SparsePolynomial::from_terms(symbols.to_vec(), terms, limits)?;
				let kernel = symbolic.lower(&mut F64Backend)?;
				let enclosure = symbolic.lower(&mut Interval64Backend)?;
				coefficients.push(CoefficientTerm {
					row,
					powers,
					symbolic,
					kernel,
					enclosure,
				});
			}
			for (column, &symbol) in symbols.iter().take(dimension).enumerate() {
				if p.terms().any(|(powers, _)| powers[column] > 0) {
					let derivative = p.differentiate(symbol)?;
					derivatives.push((row, column, derivative.lower(&mut F64Backend)?));
				}
			}
			kernels.push(p.lower(&mut F64Backend)?);
			if retained_bytes > limits.max_bytes
				|| work > limits.max_work
				|| coefficients.len() > limits.max_terms
			{
				return Err(CfdError::InvalidInput(
					"complete polynomial ODE exceeds aggregate budget",
				));
			}
		}
		Ok(Self {
			dimension,
			components,
			kernels,
			derivatives,
			coefficients,
			limits,
			retained_bytes,
		})
	}
	/// Complete physical dimension.
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.dimension
	}
	/// Exact equations supplied to the shared compiler.
	#[must_use]
	pub fn components(&self) -> &[SparsePolynomial] {
		&self.components
	}
	/// State symbols followed optionally by time.
	#[must_use]
	pub fn symbols(&self) -> &[Symbol] {
		self.components[0].symbols()
	}
	/// Canonical coefficients without a dense cubic tensor.
	#[must_use]
	pub fn coefficient_terms(&self) -> &[CoefficientTerm] {
		&self.coefficients
	}
	/// Construction limits carried to subsequent symbolic consumers.
	#[must_use]
	pub const fn limits(&self) -> PolynomialLimits {
		self.limits
	}
	/// Conservatively modeled retained exact forms and prepared kernels.
	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.retained_bytes
	}
	/// Whether the external source is symbolically zero for every time, not merely sampled zero.
	#[must_use]
	pub fn source_identically_zero(&self) -> bool {
		self.coefficients
			.iter()
			.all(|t| t.powers.iter().any(|&p| p != 0))
	}
	pub(super) fn inputs(&self, time: f64, state: &[f64]) -> Result<Vec<f64>, CfdError> {
		if !time.is_finite()
			|| state.len() != self.dimension
			|| state.iter().any(|v| !v.is_finite())
		{
			return Err(CfdError::InvalidInput(
				"invalid complete polynomial state or time",
			));
		}
		let mut inputs = state.to_vec();
		if self.symbols().len() > self.dimension {
			inputs.push(time);
		}
		Ok(inputs)
	}
	/// Evaluate lowered kernels; no symbolic work occurs in the numerical loop.
	/// # Errors
	/// Rejects malformed states, nonfinite time or arithmetic overflow.
	pub fn drift(&self, time: f64, state: &[f64]) -> Result<Vec<f64>, CfdError> {
		let inputs = self.inputs(time, state)?;
		self.kernels
			.iter()
			.map(|k| Ok(k.evaluate(&mut F64Backend, &inputs)?))
			.collect()
	}
	/// Evaluate the shared symbolic derivatives as a bounded dense Jacobian.
	/// # Errors
	/// Rejects malformed inputs and allocations exceeding the retained construction budget.
	pub fn jacobian(&self, time: f64, state: &[f64]) -> Result<Vec<Vec<f64>>, CfdError> {
		let bytes = self
			.dimension
			.checked_mul(self.dimension)
			.and_then(|n| n.checked_mul(8))
			.and_then(|n| n.checked_add(self.retained_bytes))
			.ok_or(CfdError::InvalidInput("Jacobian size overflow"))?;
		if bytes > self.limits.max_bytes {
			return Err(CfdError::InvalidInput("Jacobian exceeds storage budget"));
		}
		let inputs = self.inputs(time, state)?;
		let mut result = vec![vec![0.; self.dimension]; self.dimension];
		for (i, j, kernel) in &self.derivatives {
			result[*i][*j] = kernel.evaluate(&mut F64Backend, &inputs)?;
		}
		Ok(result)
	}
	/// Classical RK4 of this same complete ODE, including time-dependent coefficients.
	/// # Errors
	/// Rejects invalid steps, malformed data and arithmetic overflow.
	pub fn integrate_rk4(
		&self,
		initial: &[f64],
		dt: f64,
		steps: u32,
	) -> Result<Vec<f64>, CfdError> {
		if !dt.is_finite() || dt <= 0. || steps > 1_000_000 {
			return Err(CfdError::InvalidInput("invalid polynomial reference step"));
		}
		self.inputs(0., initial)?;
		let attempt = crate::cases::reference_rk4::integrate(
			initial.to_vec(),
			dt,
			steps,
			usize::MAX,
			|time, state| self.drift(time, state),
			|_, time, state| self.inputs(time, state).map(|_| ()),
		);
		attempt.outcome?;
		Ok(attempt.state)
	}
}
