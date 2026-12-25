//! The physical model seam: one RK4 with work admission and accepted-state checks.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::panic_in_result_fn,
	reason = "Ordering and progress assertions fail these bounded tests directly"
)]
use quest_cfd::{CfdError, cases::physical_model::PhysicalModel};
use std::cell::Cell;

/// Unit drift in one coordinate, counting calls and rejecting one chosen accepted step.
struct Probe {
	drifts: Cell<usize>,
	accepts: Cell<usize>,
	/// The accepted state to reject, counting the initial state as zero.
	reject: Option<usize>,
}
impl Probe {
	const fn new(reject: Option<usize>) -> Self {
		Self {
			drifts: Cell::new(0),
			accepts: Cell::new(0),
			reject,
		}
	}
}
impl PhysicalModel for Probe {
	fn dimension(&self) -> usize {
		1
	}
	fn drift(&self, _: &[f64]) -> Result<Vec<f64>, CfdError> {
		self.drifts.set(self.drifts.get().saturating_add(1));
		Ok(vec![1.])
	}
	fn energy(&self, _: &[f64]) -> Result<f64, CfdError> {
		Ok(0.)
	}
	fn accept(&self, _: &[f64]) -> Result<(), CfdError> {
		let index = self.accepts.get();
		self.accepts.set(index.saturating_add(1));
		if self.reject == Some(index) {
			return Err(CfdError::InvalidInput("rejected probe state"));
		}
		Ok(())
	}
	fn work_per_step(&self) -> Result<usize, CfdError> {
		Ok(7)
	}
}

#[test]
fn work_is_admitted_before_the_first_drift_call() -> Result<(), CfdError> {
	let model = Probe::new(None);
	assert!(model.integrate(&[0.], 0.5, 3, 20).is_err());
	assert_eq!(model.drifts.get(), 0);
	assert_eq!(model.integrate(&[0.], 0.5, 3, 21)?, vec![1.5]);
	assert_eq!(model.drifts.get(), 12);
	// Every accepted state is checked: the initial one and the three steps.
	assert_eq!(model.accepts.get(), 4);
	Ok(())
}

#[test]
fn a_rejected_step_reports_the_steps_and_state_accepted_before_it() -> Result<(), CfdError> {
	for step in 1..=3 {
		let model = Probe::new(Some(step));
		let Err(CfdError::Integration(failure)) = model.integrate(&[0.], 0.5, 4, 1000) else {
			return Err(CfdError::Assembly("expected an integration failure"));
		};
		let accepted = u32::try_from(step - 1).map_err(|_| CfdError::Assembly("step"))?;
		assert_eq!(failure.progress.completed_steps, accepted);
		assert_eq!(failure.progress.attempted_step, Some(accepted + 1));
		assert_eq!(failure.state, vec![0.5 * f64::from(accepted)]);
		assert!(matches!(
			failure.source,
			CfdError::InvalidInput("rejected probe state")
		));
	}
	Ok(())
}
