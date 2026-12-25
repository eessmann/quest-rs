//! Outward interval bounds on polynomial coefficients and Carleman scaling.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Bounded coefficient indices and finite checked numerical formulas"
)]

use super::ode::PolynomialOde;
use crate::CfdError;
use quest_numerics::Interval;

/// Outward interval bounds on actual coefficients over the complete time interval.
#[derive(Clone, Debug, serde::Serialize)]
pub struct CoefficientEvidence {
	/// Spectral norm is bounded by the matrix Frobenius norm.
	pub linear_norm_upper: f64,
	/// Frobenius bound for the symmetric ordered-pair representation of F2.
	pub quadratic_norm_upper: f64,
	/// Maximum absolute ordered-pair entry, a lower bound on the F2 spectral norm.
	pub quadratic_norm_lower: f64,
	/// Supremum source Euclidean norm over the entire interval.
	pub forcing_norm_upper: f64,
	/// Gershgorin upper bound on `lambda_max((F1+F1^T)/2)`, not an eigenvalue decay assumption.
	pub logarithmic_norm_upper: f64,
	/// Whether F1 and F2 are autonomous, as required by the cited Liu setup.
	pub autonomous_linear_quadratic: bool,
	/// This checks coefficients; no full convergence theorem is automatically certified.
	pub theorem_status: String,
}
impl PolynomialOde {
	/// Compute interval norm and logarithmic-norm evidence without a dense F2 tensor.
	/// # Errors
	/// Rejects invalid horizons, interval overflow and unbudgeted dense F1 storage.
	pub fn coefficient_evidence(&self, horizon: f64) -> Result<CoefficientEvidence, CfdError> {
		if !horizon.is_finite() || horizon < 0. {
			return Err(CfdError::InvalidInput(
				"invalid coefficient evidence horizon",
			));
		}
		let bytes = self
			.dimension
			.checked_mul(self.dimension)
			.and_then(|n| n.checked_mul(size_of::<Interval>()))
			.and_then(|n| n.checked_add(self.retained_bytes))
			.ok_or(CfdError::InvalidInput("coefficient evidence size overflow"))?;
		if bytes > self.limits.max_bytes {
			return Err(CfdError::InvalidInput(
				"coefficient evidence exceeds storage budget",
			));
		}
		let zero = Interval::point(0.)?;
		let mut linear = vec![vec![zero; self.dimension]; self.dimension];
		let mut force = vec![zero; self.dimension];
		let mut quadratic = zero;
		let mut qlower = 0_f64;
		let mut autonomous = true;
		for term in &self.coefficients {
			let coefficient = term.enclosure(horizon)?;
			let degree: u32 = term.powers.iter().sum();
			if degree > 0
				&& self.symbols().len() > self.dimension
				&& term.symbolic.terms().any(|(p, _)| p[self.dimension] != 0)
			{
				autonomous = false;
			}
			if degree == 0 {
				force[term.row] = coefficient;
			} else if degree == 1 {
				let column = term
					.powers
					.iter()
					.position(|&p| p == 1)
					.ok_or(CfdError::Assembly("linear monomial"))?;
				linear[term.row][column] = coefficient;
			} else {
				let mixed = term.powers.iter().filter(|&&p| p > 0).count() == 2;
				let factor = if mixed { 0.5 } else { 1. };
				quadratic = quadratic.checked_add(
					coefficient
						.square()?
						.checked_mul(Interval::point(factor)?)?,
				)?;
				let lower = if coefficient.contains(0.) {
					0.
				} else {
					coefficient.lower().abs().min(coefficient.upper().abs())
				};
				qlower = qlower.max(
					Interval::point(lower)?
						.checked_mul(Interval::point(factor)?)?
						.lower(),
				);
			}
		}
		let mut linear_square = zero;
		let mut force_square = zero;
		let mut lognorm = f64::NEG_INFINITY;
		for i in 0..self.dimension {
			force_square = force_square.checked_add(force[i].square()?)?;
			let mut bound = linear[i][i];
			for j in 0..self.dimension {
				linear_square = linear_square.checked_add(linear[i][j].square()?)?;
				if i != j {
					let entry = linear[i][j]
						.checked_add(linear[j][i])?
						.checked_mul(Interval::point(0.5)?)?;
					let magnitude = entry.lower().abs().max(entry.upper().abs());
					bound = bound.checked_add(Interval::point(magnitude)?)?;
				}
			}
			lognorm = lognorm.max(bound.upper());
		}
		Ok(CoefficientEvidence {
			linear_norm_upper: linear_square.sqrt()?.upper(),
			quadratic_norm_upper: quadratic.sqrt()?.upper(),
			quadratic_norm_lower: qlower,
			forcing_norm_upper: force_square.sqrt()?.upper(),
			logarithmic_norm_upper: lognorm,
			autonomous_linear_quadratic: autonomous,
			theorem_status:
				"coefficient bounds only; complete Carleman convergence hypotheses not certified"
					.into(),
		})
	}
}

/// Explicit normalization choice and sufficient-condition diagnostics.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ScalingEvidence {
	/// None means the exact zero trajectory, which has no normalized quantum state.
	pub scale: Option<f64>,
	/// Initial Euclidean norm in the complete physical coordinates.
	pub initial_norm: f64,
	/// A conservative RC bound using logarithmic-norm dissipation, if defined.
	pub rc_upper: Option<f64>,
	/// Whether scaled forcing upper <= scaled quadratic lower, the additional Liu premise.
	pub corrected_forcing_hypothesis: bool,
	/// Exact-zero, experimental scaling or insufficient-dissipation evidence; never divergence.
	pub status: String,
}
impl PolynomialOde {
	/// Choose s=2||a0||, or a positive forcing-based scale for zero initial state.
	/// # Errors
	/// Rejects invalid inputs, unrepresentable scales and coefficient-bound failures.
	pub fn experimental_scaling(
		&self,
		initial: &[f64],
		horizon: f64,
	) -> Result<ScalingEvidence, CfdError> {
		self.inputs(0., initial)?;
		if !horizon.is_finite() || horizon <= 0. {
			return Err(CfdError::InvalidInput(
				"positive horizon required for scaling",
			));
		}
		let norm = initial.iter().fold(0_f64, |a, &b| a.hypot(b));
		if norm == 0. && self.source_identically_zero() {
			return Ok(ScalingEvidence {
				scale: None,
				initial_norm: 0.,
				rc_upper: None,
				corrected_forcing_hypothesis: false,
				status: "exact zero trajectory; normalized quantum solve is undefined".into(),
			});
		}
		let evidence = self.coefficient_evidence(horizon)?;
		let scale = if norm > 0. {
			2. * norm
		} else {
			2. * horizon * evidence.forcing_norm_upper
		};
		if !scale.is_finite() || scale <= 0. {
			return Err(CfdError::InvalidInput(
				"forcing/initial scaling is unrepresentable",
			));
		}
		let mut norm_square = Interval::point(0.)?;
		for &v in initial {
			norm_square = norm_square.checked_add(Interval::point(v)?.square()?)?;
		}
		let norm_bound = norm_square.sqrt()?;
		let rc_upper = if norm_bound.lower() > 0. && evidence.logarithmic_norm_upper < 0. {
			Some(
				norm_bound
					.checked_mul(Interval::point(evidence.quadratic_norm_upper)?)?
					.checked_add(
						Interval::point(evidence.forcing_norm_upper)?.checked_div(norm_bound)?,
					)?
					.checked_div(Interval::point(-evidence.logarithmic_norm_upper)?)?
					.upper(),
			)
		} else {
			None
		};
		let corrected_forcing_hypothesis = forcing_hypothesis(
			evidence.forcing_norm_upper,
			scale,
			evidence.quadratic_norm_lower,
		)?;
		Ok(ScalingEvidence {
			scale: Some(scale),
			initial_norm: norm,
			rc_upper,
			corrected_forcing_hypothesis,
			status: if norm == 0. {
				"experimental forcing-based scale; RC undefined for zero initial state".into()
			} else {
				"experimental full-coordinate scale; insufficient theorem evidence is not divergence".into()
			},
		})
	}
}

fn forcing_hypothesis(
	forcing_upper: f64,
	scale: f64,
	quadratic_lower: f64,
) -> Result<bool, CfdError> {
	let left = Interval::point(forcing_upper)?.checked_div(Interval::point(scale)?)?;
	let right = Interval::point(scale)?.checked_mul(Interval::point(quadratic_lower)?)?;
	Ok(left.upper() <= right.lower())
}
#[cfg(test)]
#[allow(
	clippy::panic_in_result_fn,
	reason = "Independent exact dyadic boundary regression"
)]
mod forcing_boundary_test {
	#[test]
	fn rounded_equality_does_not_prove_the_forcing_premise() -> Result<(), super::CfdError> {
		// Exact dyadics give lhs > rhs, although both nearest operations round equal.
		use quest_mathcore::{
			arithmetic::ExactConstant,
			multivariate::{PolynomialLimits, rational_constant},
		};
		let exact = |x| rational_constant(&ExactConstant::Binary64(x), PolynomialLimits::default());
		let f = exact(2.923_015_864_176_111_5)?;
		let s = exact(1.650_934_473_039_853_9)?;
		let q = exact(1.072_436_286_667_542_8)?;
		assert!(f / &s > s * q);
		assert!(!super::forcing_hypothesis(
			2.923_015_864_176_111_5,
			1.650_934_473_039_853_9,
			1.072_436_286_667_542_8
		)?);
		Ok(())
	}
}
