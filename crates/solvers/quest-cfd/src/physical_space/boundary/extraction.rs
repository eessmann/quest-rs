//! Polynomial ODE extraction for complete polynomial-time BDM1/BDM2 boundaries.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Admission bounds all complete physical arrays and finite quadrature arithmetic"
)]

use super::super::{dot, reserved};
use super::types::{BoundaryExtractionLimits, PolynomialBoundary, add, invalid, mul};
use crate::CfdError;

impl crate::polynomial::PolynomialOde {
	/// Extract complete known polynomial-time BDM1/P0 or BDM2/P1 dynamics.
	///
	/// Joint quadratic polarization uses all coordinates plus every supplied time
	/// power as independent data modes. `MathCore` coalesces their exact recorded
	/// dyadic coefficients after replacing mode k by t^k and differentiating ell.
	/// Time is external; no physical coordinate is removed. This is a numerical
	/// snapshot of the finite assembly, not an exact roundoff certificate.
	/// # Errors
	/// Rejects joint dimension above64, aggregate query/byte/work limits, polynomial
	/// limits or failed independent physical-time comparisons.
	#[allow(
		clippy::too_many_lines,
		reason = "Joint extraction admission, exact time substitution and numerical evidence form one reviewable operation"
	)]
	pub fn from_polynomial_boundary(
		problem: &PolynomialBoundary<'_>,
		limits: BoundaryExtractionLimits,
	) -> Result<crate::polynomial::PolynomialSnapshot, CfdError> {
		use quest_mathcore::{
			RBig,
			arithmetic::ExactConstant,
			exact::{Owner, Symbol},
			multivariate::{SparsePolynomial, rational_constant},
		};
		let n = problem.dimension();
		let modes = problem.coefficients.len();
		let joint = add(n, modes)?;
		if n == 0
			|| joint > 64
			|| joint > limits.polynomial.max_variables
			|| add(n, 1)? > limits.polynomial.max_variables
			|| mul(modes - 1, 2)?.checked_add(2).is_none_or(|d| {
				u32::try_from(d).map_or(true, |degree| degree > limits.polynomial.max_degree)
			}) {
			return Err(invalid());
		}
		let queries = add(add(mul(2, mul(joint, joint)?)?, 8)?, 21)?;
		let per_row = add(add(1, joint)?, mul(joint, add(joint, 1)?)? / 2)?;
		let terms = mul(joint, per_row)?;
		let work = add(
			mul(queries, problem.resources.drift_work)?,
			mul(mul(terms, add(joint, 8)?)?, 4096)?,
		)?;
		let bytes = add(
			problem.resources.peak_bytes,
			mul(limits.polynomial.max_bytes, 4)?,
		)?;
		if queries > limits.max_drift_evaluations
			|| work > limits.max_work
			|| bytes > limits.max_bytes
			|| terms > limits.polynomial.max_terms
		{
			return Err(invalid());
		}
		let mut snapshot = crate::polynomial::snapshot_quadratic(
			joint,
			|point| {
				let state = &point[..n];
				let modes = &point[n..];
				let u = problem.coefficients_with_modes(state, modes)?;
				let f = problem.force(&u, modes, false, false)?;
				let mut out = problem
					.space
					.chart
					.iter()
					.map(|q| dot(q, &f))
					.collect::<Vec<_>>();
				out.resize(joint, 0.);
				Ok(out)
			},
			limits.polynomial,
		)?;
		let symbols = (0..=n)
			.map(|i| {
				Ok(Symbol::new(
					Owner::new(0x4346_4442_4354_494d),
					u64::try_from(i).map_err(|_| invalid())?,
				))
			})
			.collect::<Result<Vec<_>, CfdError>>()?;
		let mut equations = reserved(n)?;
		for (row, p) in snapshot.dynamics.components().iter().take(n).enumerate() {
			let mut output = reserved(add(p.terms().count(), modes)?)?;
			for (powers, coefficient) in p.terms() {
				let mut exponents = powers[..n].to_vec();
				let mut time = 0u32;
				for (k, &exponent) in powers[n..].iter().enumerate() {
					time = time
						.checked_add(
							exponent
								.checked_mul(u32::try_from(k).map_err(|_| invalid())?)
								.ok_or_else(invalid)?,
						)
						.ok_or_else(invalid)?;
				}
				exponents.push(time);
				output.push((exponents, coefficient.clone()));
			}
			for (k, projection) in problem.lifting_projection.iter().enumerate().skip(1) {
				let mut powers = vec![0; n + 1];
				powers[n] = u32::try_from(k - 1).map_err(|_| invalid())?;
				let coefficient = -rational_constant(
					&ExactConstant::Binary64(projection[row]),
					limits.polynomial,
				)? * RBig::from(u32::try_from(k).map_err(|_| invalid())?);
				output.push((powers, coefficient));
			}
			equations.push(SparsePolynomial::from_terms(
				symbols.clone(),
				output,
				limits.polynomial,
			)?);
		}
		snapshot.dynamics = Self::from_polynomials(equations, n, limits.polynomial)?;
		// Independent off-node physical times and complete nonzero states test the
		// transformed residual rather than merely reproducing extraction samples.
		for probe in 1..=7u32 {
			let time = f64::from(probe) * 0.23 - 0.7;
			let state = (0..n)
				.map(|i| {
					Ok((f64::from(u32::try_from(i + 1).map_err(|_| invalid())?)
						* f64::from(probe)
						* 0.173)
						.sin()
						* 0.03)
				})
				.collect::<Result<Vec<_>, CfdError>>()?;
			let direct = problem.drift(time, &state)?;
			let reconstructed = snapshot.dynamics.drift(time, &state)?;
			for (a, b) in direct.iter().zip(&reconstructed) {
				let error = (a - b).abs();
				snapshot.evidence.independent_probe_max_error =
					snapshot.evidence.independent_probe_max_error.max(error);
				snapshot.evidence.independent_probe_scaled_error = snapshot
					.evidence
					.independent_probe_scaled_error
					.max(error / a.abs().max(1.));
			}
			snapshot.evidence.drift_evaluations = add(snapshot.evidence.drift_evaluations, 1)?;
		}
		if snapshot.evidence.independent_probe_scaled_error > 2e-9 {
			return Err(CfdError::Assembly(
				"complete polynomial-time boundary snapshot failed independent probes",
			));
		}
		snapshot.evidence.physical_dimension = n;
		snapshot.evidence.status="numerical joint quadratic snapshot of complete BDM1/P0 or BDM2/P1 with general admitted polynomial-time full lifting, prescribed trace, body force and lifting derivative; external time is not a physical coordinate; exact recorded dyadics and probe evidence do not certify original assembly roundoff".into();
		Ok(snapshot)
	}
}
