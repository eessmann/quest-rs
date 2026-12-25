//! The physical model seam: what every catalogue case integrates, samples and extracts from.
use crate::{
	CfdError,
	cases::reference_rk4::{self, Rk4Attempt},
	polynomial::{PolynomialEvidence, PolynomialProduct, PolynomialSnapshot, snapshot_quadratic},
};
use quest_mathcore::multivariate::PolynomialLimits;
use std::sync::Arc;

pub use crate::cases::reference_rk4::Rk4Progress;

/// An integration that stopped early, with everything it had accepted.
#[derive(Debug, thiserror::Error)]
#[error("{source} after {} accepted RK4 steps", progress.completed_steps)]
pub struct IntegrationFailure {
	/// Why the attempted step was rejected.
	pub source: CfdError,
	/// Accepted steps and attempted callbacks.
	pub progress: Rk4Progress,
	/// The last accepted state.
	pub state: Vec<f64>,
}

/// The final state of an attempt that accepted every step.
pub(crate) fn finished(attempt: Rk4Attempt) -> Result<Vec<f64>, CfdError> {
	match attempt.outcome {
		Ok(()) => Ok(attempt.state),
		Err(source) => Err(CfdError::Integration(Box::new(IntegrationFailure {
			source,
			progress: attempt.progress,
			state: attempt.state,
		}))),
	}
}

/// Total modeled work of `steps` steps, or a rejection beyond `max_work`.
pub(crate) fn admit_work(
	work_per_step: usize,
	steps: u32,
	max_work: usize,
) -> Result<usize, CfdError> {
	usize::try_from(steps)
		.ok()
		.and_then(|steps| work_per_step.checked_mul(steps))
		.filter(|&work| work <= max_work)
		.ok_or(CfdError::InvalidInput(
			"classical integration exceeds its work limit",
		))
}

/// Modeled work of one RK4 step of a BDM-family assembly: dense chart and viscosity products over
/// the broken coefficients, then every volume and facet sample, over four drift calls.
pub(crate) fn bdm_work_per_step(
	local_velocity: usize,
	samples: usize,
	local_velocity_per_cell: usize,
) -> Result<usize, CfdError> {
	let dense = local_velocity
		.checked_mul(local_velocity)
		.and_then(|n| n.checked_mul(64));
	let quadrature = samples
		.checked_mul(local_velocity_per_cell)
		.and_then(|n| n.checked_mul(512));
	dense
		.zip(quadrature)
		.and_then(|(dense, quadrature)| dense.checked_add(quadrature))
		.ok_or(CfdError::InvalidInput("physical integration work overflow"))
}

/// The complete physical ODE of one assembled DG discretization.
pub trait PhysicalModel {
	/// Complete independent coordinate count, never a reduced-model dimension.
	fn dimension(&self) -> usize;
	/// The assembled DG right-hand side at one state.
	/// # Errors
	/// Rejects malformed states and numerical overflow.
	fn drift(&self, state: &[f64]) -> Result<Vec<f64>, CfdError>;
	/// The model's conserved or dissipated quadratic energy.
	/// # Errors
	/// Rejects malformed states and numerical overflow.
	fn energy(&self, state: &[f64]) -> Result<f64, CfdError>;
	/// Check one state before integration accepts it.
	/// # Errors
	/// Rejects a state the model cannot represent.
	fn accept(&self, state: &[f64]) -> Result<(), CfdError> {
		let _ = state;
		Ok(())
	}
	/// Modeled scalar operations of one RK4 step, including its four drift evaluations.
	/// # Errors
	/// Rejects a count that is not representable.
	fn work_per_step(&self) -> Result<usize, CfdError>;
	/// The drift as exact polynomials, extracted by polarization unless the model recorded them.
	/// # Errors
	/// Rejects extraction beyond 64 coordinates or `limits`, and a failed comparison against
	/// the drift on independent probe states.
	fn polynomial_ode(&self, limits: PolynomialLimits) -> Result<PolynomialProduct, CfdError> {
		let PolynomialSnapshot { dynamics, evidence } =
			snapshot_quadratic(self.dimension(), |state| self.drift(state), limits)?;
		Ok(PolynomialProduct {
			ode: Arc::new(dynamics),
			evidence: PolynomialEvidence::Extracted(evidence),
		})
	}
	/// Integrate the drift by classical RK4, admitting `steps * work_per_step` first.
	/// # Errors
	/// Rejects malformed states, invalid steps, more than one million steps and work beyond
	/// `max_work` before the first drift call.
	fn integrate(
		&self,
		initial: &[f64],
		dt: f64,
		steps: u32,
		max_work: usize,
	) -> Result<Vec<f64>, CfdError> {
		admit_work(self.work_per_step()?, steps, max_work)?;
		if initial.len() != self.dimension() {
			return Err(CfdError::InvalidInput(
				"initial state has the wrong physical dimension",
			));
		}
		self.accept(initial)?;
		// Six complete vectors live at once; the rest is slack for returned drift capacity.
		let scratch_bytes = self
			.dimension()
			.checked_mul(128)
			.ok_or(CfdError::InvalidInput("classical integration scratch"))?;
		let attempt = reference_rk4::integrate(
			initial.to_vec(),
			dt,
			steps,
			scratch_bytes,
			|_, state| self.drift(state),
			|_, _, state| self.accept(state),
		);
		finished(attempt)
	}
}
