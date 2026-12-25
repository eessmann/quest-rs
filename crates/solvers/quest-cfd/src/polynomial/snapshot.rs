//! Quadratic polarization snapshots and recorded-vs-extracted evidence.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Bounded coefficient indices and finite checked numerical formulas"
)]

use super::ode::PolynomialOde;
use crate::{CfdError, cases::physical_model::PhysicalModel};
use quest_mathcore::{
	exact::Symbol,
	multivariate::{PolynomialLimits, SparsePolynomial},
};
use std::{collections::BTreeMap, sync::Arc};

/// Evidence for a numerical coefficient snapshot of a known quadratic DG assembly.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SnapshotEvidence {
	/// All original physical chart coordinates, including means.
	pub physical_dimension: usize,
	/// Actual calls to the assembled DG drift.
	pub drift_evaluations: usize,
	/// Maximum absolute error on independent full-state probes.
	pub independent_probe_max_error: f64,
	/// Maximum error divided by max(1, drift magnitude).
	pub independent_probe_scaled_error: f64,
	/// Heuristic floating-point subtraction scale, explicitly not an interval proof.
	pub coefficient_roundoff_scale_estimate: f64,
	/// Distinguishes exact recorded dyadics from the numerical extraction of the original model.
	pub status: String,
}
/// Complete polynomial snapshot with separate numerical extraction evidence.
#[derive(Clone, Debug)]
pub struct PolynomialSnapshot {
	/// Every physical equation, compiled from recorded binary64 coefficient dyadics.
	pub dynamics: PolynomialOde,
	/// Actual independent comparison evidence.
	pub evidence: SnapshotEvidence,
}
/// How a model's polynomial ODE was obtained.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
pub enum PolynomialEvidence {
	/// The model recorded its coefficients while it was assembled.
	Recorded {
		/// What was recorded.
		status: &'static str,
	},
	/// The coefficients were extracted from the drift by polarization.
	Extracted(SnapshotEvidence),
}
/// A physical model's polynomial ODE together with how it was obtained.
#[derive(Clone, Debug)]
pub struct PolynomialProduct {
	/// The model's drift as exact polynomials in its coordinates.
	pub ode: Arc<PolynomialOde>,
	/// Recorded or extracted coefficients, with the extraction's comparison evidence.
	pub evidence: PolynomialEvidence,
}
impl PolynomialOde {
	/// Snapshot complete BDM1 dynamics with prescribed trace scale `g(t)=offset+rate*t`.
	///
	/// The known drift is quadratic jointly in chart coordinates and this affine
	/// time parameter. Polarization therefore captures the entire polynomial, including
	/// `-Q^T M l g'`. The last symbol becomes external time after extraction; it is
	/// never an additional physical coordinate in either lifted representation.
	/// # Errors
	/// Rejects nonfinite boundary data, complete extraction budgets and failed probes.
	pub fn from_simplex_bdm1_affine_boundary(
		model: &crate::geometry::simplex::SimplexBdm,
		offset: f64,
		rate: f64,
		limits: PolynomialLimits,
	) -> Result<PolynomialSnapshot, CfdError> {
		if !offset.is_finite() || !rate.is_finite() {
			return Err(CfdError::InvalidInput("nonfinite affine boundary data"));
		}
		let dimension = model.dimension();
		let mut snapshot = snapshot_quadratic(
			dimension
				.checked_add(1)
				.ok_or(CfdError::InvalidInput("boundary scope overflow"))?,
			|x| {
				let mut result = model.drift_with_boundary_scale(
					&x[..dimension],
					offset + rate * x[dimension],
					rate,
				)?;
				result.push(0.);
				Ok(result)
			},
			limits,
		)?;
		let Self { mut components, .. } = snapshot.dynamics;
		components.pop();
		snapshot.dynamics = Self::from_polynomials(components, dimension, limits)?;
		snapshot.evidence.physical_dimension = dimension;
		snapshot.evidence.status = "numerical centered-polarization snapshot of complete BDM1 with affine prescribed trace and lifting derivative; external time is not a physical coordinate; recorded coefficients are exact dyadics, probe evidence is not an exact assembly proof".into();
		Ok(snapshot)
	}
	/// Apply an explicitly supplied polynomial lifting u=a+l(t), including -dl/dt.
	/// # Errors
	/// Rejects scopes, state-dependent liftings, missing time symbols and symbolic budgets.
	pub fn with_lifting(&self, lifting: Vec<SparsePolynomial>) -> Result<Self, CfdError> {
		if lifting.len() != self.dimension
			|| self.symbols().len() != self.dimension + 1
			|| lifting.iter().any(|p| {
				p.symbols() != self.symbols()
					|| p.terms()
						.any(|(powers, _)| powers[..self.dimension].iter().any(|&e| e != 0))
			}) {
			return Err(CfdError::InvalidInput(
				"polynomial lifting requires one time-only polynomial per physical coordinate",
			));
		}
		let mut bytes = self.retained_bytes;
		for p in &lifting {
			bytes = bytes
				.checked_add(p.retained_bytes()?)
				.ok_or(CfdError::InvalidInput("lifting storage overflow"))?;
		}
		let expanded_terms = self
			.components
			.iter()
			.try_fold(0usize, |sum, p| sum.checked_add(p.terms().count()))
			.and_then(|n| {
				n.checked_mul(
					lifting
						.iter()
						.map(|p| p.terms().count())
						.max()
						.unwrap_or(0)
						.checked_add(1)?
						.checked_pow(2)?,
				)
			})
			.ok_or(CfdError::InvalidInput("lifting expansion budget overflow"))?;
		let expansion_bytes = expanded_terms
			.checked_mul(
				self.symbols()
					.len()
					.checked_mul(128)
					.and_then(|n| {
						n.checked_add(
							self.limits
								.max_coefficient_bits
								.checked_add(7)?
								.checked_div(8)?
								.checked_mul(64)?,
						)
					})
					.and_then(|n| n.checked_add(1024))
					.ok_or(CfdError::InvalidInput("lifting storage overflow"))?,
			)
			.and_then(|n| n.checked_add(bytes))
			.ok_or(CfdError::InvalidInput("lifting storage overflow"))?;
		if expanded_terms > self.limits.max_terms || expansion_bytes > self.limits.max_bytes {
			return Err(CfdError::InvalidInput(
				"polynomial lifting exceeds expansion budget",
			));
		}
		let substitutions = self
			.symbols()
			.iter()
			.take(self.dimension)
			.copied()
			.zip(&lifting)
			.enumerate()
			.map(|(index, (symbol, shift))| {
				Ok((
					symbol,
					SparsePolynomial::variable(self.symbols().to_vec(), index, self.limits)?
						.add(shift)?,
				))
			})
			.collect::<Result<BTreeMap<_, _>, CfdError>>()?;
		let time = self.symbols()[self.dimension];
		let components = self
			.components
			.iter()
			.zip(lifting)
			.map(|(p, l)| {
				Ok(p.substitute(&substitutions)?
					.subtract(&l.differentiate(time)?)?)
			})
			.collect::<Result<Vec<_>, CfdError>>()?;
		Self::from_polynomials(components, self.dimension, self.limits)
	}
}
// This crate-private adapter is used only for the known DG implementations and
// their complete polynomial-time boundary adapter.
// Finite sampling is deliberately not presented as a polynomiality proof for arbitrary closures.
#[allow(
	clippy::too_many_lines,
	reason = "One bounded numerical extraction records all probes and their evidence"
)]
pub fn snapshot_quadratic(
	dimension: usize,
	evaluate: impl Fn(&[f64]) -> Result<Vec<f64>, CfdError>,
	limits: PolynomialLimits,
) -> Result<PolynomialSnapshot, CfdError> {
	use quest_mathcore::{
		arithmetic::ExactConstant, exact::Owner, multivariate::rational_constant,
	};
	if dimension == 0 || dimension > 64 || dimension > limits.max_variables {
		return Err(CfdError::InvalidInput(
			"bounded BDM polynomial snapshot requires 1..64 complete coordinates",
		));
	}
	let per_equation = dimension
		.checked_add(1)
		.and_then(|n| n.checked_add(dimension.checked_mul(dimension.checked_add(1)?)? / 2))
		.ok_or(CfdError::InvalidInput("snapshot term count overflow"))?;
	let term_count = per_equation
		.checked_mul(dimension)
		.ok_or(CfdError::InvalidInput("snapshot term count overflow"))?;
	let bytes = term_count
		.checked_mul(
			dimension
				.checked_mul(128)
				.and_then(|n| n.checked_add(2048))
				.ok_or(CfdError::InvalidInput("snapshot storage overflow"))?,
		)
		.ok_or(CfdError::InvalidInput("snapshot storage overflow"))?;
	let work = term_count
		.checked_mul(
			dimension
				.checked_add(8)
				.ok_or(CfdError::InvalidInput("snapshot work overflow"))?,
		)
		.and_then(|n| n.checked_mul(16))
		.ok_or(CfdError::InvalidInput("snapshot work overflow"))?;
	if term_count > limits.max_terms || bytes > limits.max_bytes || work > limits.max_work {
		return Err(CfdError::InvalidInput(
			"complete BDM polynomial snapshot exceeds budget",
		));
	}
	let symbols = (0..dimension)
		.map(|i| {
			Ok(Symbol::new(
				Owner::new(0x4346_4442_444d_534e),
				u64::try_from(i).map_err(|_| CfdError::InvalidInput("snapshot symbol index"))?,
			))
		})
		.collect::<Result<Vec<_>, CfdError>>()?;
	let mut calls = 0usize;
	let mut max_sample = 0_f64;
	let mut sample = |state: &[f64]| {
		let value = evaluate(state)?;
		if value.len() != dimension || value.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::Assembly("invalid BDM snapshot sample"));
		}
		calls += 1;
		for v in &value {
			max_sample = max_sample.max(v.abs());
		}
		Ok(value)
	};
	let zero = sample(&vec![0.; dimension])?;
	let mut terms = vec![Vec::new(); dimension];
	let mut add = |row: usize, powers: Vec<u32>, value: f64| -> Result<(), CfdError> {
		if value != 0. {
			terms[row].push((
				powers,
				rational_constant(&ExactConstant::Binary64(value), limits)?,
			));
		}
		Ok(())
	};
	for (row, &value) in zero.iter().enumerate() {
		add(row, vec![0; dimension], value)?;
	}
	for axis in 0..dimension {
		let mut state = vec![0.; dimension];
		state[axis] = 1.;
		let positive = sample(&state)?;
		state[axis] = -1.;
		let negative = sample(&state)?;
		for row in 0..dimension {
			let mut p = vec![0; dimension];
			p[axis] = 1;
			add(row, p, 0.5 * (positive[row] - negative[row]))?;
			let mut p = vec![0; dimension];
			p[axis] = 2;
			add(
				row,
				p,
				0.5 * positive[row] + 0.5 * negative[row] - zero[row],
			)?;
		}
		for second in axis + 1..dimension {
			let mut values = Vec::new();
			for (a, b) in [(1., 1.), (1., -1.), (-1., 1.), (-1., -1.)] {
				state[axis] = a;
				state[second] = b;
				values.push(sample(&state)?);
			}
			state[second] = 0.;
			for row in 0..dimension {
				let mut p = vec![0; dimension];
				p[axis] = 1;
				p[second] = 1;
				add(
					row,
					p,
					0.25 * (values[0][row] - values[1][row] - values[2][row] + values[3][row]),
				)?;
			}
		}
	}
	let components = terms
		.into_iter()
		.map(|t| SparsePolynomial::from_terms(symbols.clone(), t, limits))
		.collect::<Result<Vec<_>, _>>()?;
	let dynamics = PolynomialOde::from_polynomials(components, dimension, limits)?;
	let mut max_error = 0_f64;
	let mut scaled_error = 0_f64;
	for probe in 1..=7u32 {
		let state = (0..dimension)
			.map(|i| {
				let index =
					u32::try_from(i).map_err(|_| CfdError::InvalidInput("snapshot probe index"))?;
				Ok((f64::from((index + 1) * probe) * 0.731).sin() * (f64::from(probe) * 0.17))
			})
			.collect::<Result<Vec<_>, CfdError>>()?;
		let direct = sample(&state)?;
		let reconstructed = dynamics.drift(0., &state)?;
		for (a, b) in direct.iter().zip(reconstructed) {
			let error = (a - b).abs();
			max_error = max_error.max(error);
			scaled_error = scaled_error.max(error / a.abs().max(1.));
		}
	}
	if scaled_error > 2e-10 {
		return Err(CfdError::Assembly(
			"BDM quadratic snapshot failed independent probes",
		));
	}
	Ok(PolynomialSnapshot{dynamics,evidence:SnapshotEvidence{physical_dimension:dimension,drift_evaluations:calls,independent_probe_max_error:max_error,independent_probe_scaled_error:scaled_error,coefficient_roundoff_scale_estimate:128.*f64::EPSILON*max_sample,status:"numerical centered-polarization snapshot of known quadratic BDM assembly; recorded coefficients are exact dyadics, but probe and roundoff evidence is not an exact assembly proof".into()}})
}
