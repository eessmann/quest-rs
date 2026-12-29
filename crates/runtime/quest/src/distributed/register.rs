//! Scoped distributed state vectors. Only `QuEST` owns quantum storage.
use super::{Job, StateVector};
use crate::{
	DeploymentSnapshot, Error, QubitCount, Register, Result,
	collective::{CollectiveEnvironment, ExecutionContext, Operation, Sequence, Step},
};
use std::cell::RefMut;

impl<'job> Job<'job> {
	/// Allocate on the group's actual deployment after admitting a local
	/// partition, workspace and job storage on every participating rank.
	///
	/// # Errors
	/// Rejects unequal or invalid widths and insufficient capacity.
	pub fn state_vector(&self, width: usize) -> Result<StateVector<'_, 'job>> {
		self.environment.step(Operation::StateVector, &[], |step| {
			let count = QubitCount::new(width)?;
			step.require_equal(&count.native().to_le_bytes());
			let reservation = self
				.environment
				.admit_state_vector_local(count, step.ranks())?;
			let slot = self.registers.reserve(&self.environment.resources)?;
			step.commit((reservation, slot), |(reservation, slot), effect| {
				let register = Register::allocate_admitted(reservation, count)?;
				let deployment = register.deployment().compiler_snapshot()?;
				// The snapshot checks the partition against the observed width
				// and rank count. A different native placement invalidates the
				// reservation after commitment, so this is a backend failure.
				let capabilities = self.view().capabilities();
				if (deployment.rank(), deployment.nodes()) != (self.rank(), self.ranks())
					|| deployment.gpu() != capabilities.gpu
					|| deployment.multithreaded() != capabilities.multithreaded
				{
					return Err(Error::DeploymentMismatch {
						reason: "native register differs from the admitted group",
					});
				}
				let sequence = effect.sequence();
				slot.publish(sequence, register);
				Ok(StateVector {
					job: self,
					sequence,
					deployment,
				})
			})
		})
	}

	pub(super) fn release_register(&self, sequence: Sequence) -> Result<()> {
		self.environment
			.step(Operation::ReleaseRegister, &[sequence], |step| {
				step.commit((), |(), _| self.registers.remove(sequence))
			})
	}
}

impl<'job> StateVector<'_, 'job> {
	/// Release the register and its storage before the driver returns.
	/// Every rank must release the same register at this point.
	///
	/// # Errors
	/// Propagates a rejection of the teardown step.
	pub fn release(self) -> Result<()> {
		self.job.release_register(self.sequence)
	}

	/// Actual register placement on this group rank.
	#[must_use]
	pub const fn deployment(&self) -> DeploymentSnapshot {
		self.deployment
	}

	/// A selection is a common input, including on Run. Only teardown
	/// includes the resource identity in its handshake.
	pub(super) fn selected(
		&self,
		step: &mut Step<'_, CollectiveEnvironment<'job, 'job>>,
	) -> Result<RefMut<'_, Register<'job, crate::StateVector>>> {
		step.require_equal(&self.sequence.get().to_le_bytes());
		self.job.registers.borrow_mut(self.sequence)
	}

	/// Replace the current state with the zero basis state.
	///
	/// # Errors
	/// Rejects unequal register selections.
	#[expect(
		clippy::needless_pass_by_ref_mut,
		reason = "Mutating a job-owned register requires an exclusive handle"
	)]
	pub fn init_zero(&mut self) -> Result<()> {
		self.job.environment.step(Operation::InitZero, &[], |step| {
			let state = self.selected(step)?;
			step.commit(state, |mut state, _| state.init_zero())
		})
	}

	/// Return the squared norm of the complete state.
	///
	/// # Errors
	/// Rejects an indeterminate state or unequal register selections.
	pub fn total_probability(&self) -> Result<f64> {
		self.job
			.environment
			.step(Operation::TotalProbability, &[], |step| {
				let state = self.selected(step)?;
				state.require_determinate()?;
				step.commit(state, |state, _| state.total_probability())
			})
	}
}

#[cfg(test)]
impl StateVector<'_, '_> {
	#[expect(
		clippy::needless_pass_by_ref_mut,
		reason = "Mutating a job-owned register requires an exclusive handle"
	)]
	pub(super) fn init_plus(&mut self) -> Result<()> {
		self.job.environment.step(Operation::InitPlus, &[], |step| {
			let state = self.selected(step)?;
			step.commit(state, |mut state, _| state.init_plus())
		})
	}

	/// Small independent comparisons only. Every rank requests the same
	/// global index in the same order.
	pub(super) fn amplitude(&self, index: usize) -> Result<crate::Complex64> {
		self.job
			.environment
			.step(Operation::ReadAmplitude, &[], |step| {
				step.require_equal(&index.to_le_bytes());
				let state = self.selected(step)?;
				state.require_determinate()?;
				if index >= state.dimension() {
					return Err(Error::Index {
						index,
						bound: state.dimension(),
					});
				}
				step.commit(state, |state, _| state.amplitude(index))
			})
	}
}
