//! One collective step for preparation and one for each use of the closed plan.
use super::{Job, PreparedCoherentProgram, StateVector};
use crate::{
	Error, PreparationReport, Result, RunOutput,
	collective::{ExecutionContext, Operation, Sequence},
	execution::coherent::{Limits, Placement},
	preparation::GateRecipeLibrary,
};
use quest_compile::{
	__macro_support::Invocation, language::vm::direct::prepared::PreparedDispatch,
};

impl<'job> Job<'job> {
	/// Borrow the selected state for its actual deployment. The prepared
	/// owner retains that deployment and releases the borrow on return.
	///
	/// # Errors
	/// Rejects construction or admission failures and unequal common inputs.
	pub fn prepare_coherent(
		&self,
		state: &StateVector<'_, 'job>,
		build: impl FnOnce() -> Result<(Invocation, PreparedDispatch)>,
	) -> Result<PreparedCoherentProgram<'_, 'job>> {
		self.prepare_coherent_using(state, None, build)
	}

	/// Use a bounded local library. Entries can outlive a rejected preparation.
	///
	/// # Errors
	/// As for [`Self::prepare_coherent`].
	pub fn prepare_coherent_with_library(
		&self,
		state: &StateVector<'_, 'job>,
		library: &mut GateRecipeLibrary,
		build: impl FnOnce() -> Result<(Invocation, PreparedDispatch)>,
	) -> Result<PreparedCoherentProgram<'_, 'job>> {
		self.prepare_coherent_using(state, Some(library), build)
	}

	fn prepare_coherent_using(
		&self,
		state: &StateVector<'_, 'job>,
		library: Option<&mut GateRecipeLibrary>,
		build: impl FnOnce() -> Result<(Invocation, PreparedDispatch)>,
	) -> Result<PreparedCoherentProgram<'_, 'job>> {
		self.environment.step(Operation::Prepare, &[], |step| {
			let (source, dispatch) = build()?;
			step.require_equal(&state.sequence.get().to_le_bytes());
			let resources = &self.environment.resources;
			let slot = self.plans.reserve(resources)?;
			let slot_bytes = slot.as_ref().bytes();
			let placement = Placement {
				deployment: state.deployment(),
				rank: step.rank(),
				ranks: step.ranks(),
				slot,
			};
			let admission = resources.admit_coherent(
				source,
				&dispatch,
				placement,
				library,
				Limits {
					work: usize::MAX,
					output_bytes: usize::MAX,
				},
			)?;
			let mut report = admission.preparation_report();
			report.retained_bytes = report
				.retained_bytes
				.checked_add(slot_bytes)
				.ok_or(Error::Overflow)?;
			let profiles = admission.prepared_routine_profiles();
			step.require_equal(admission.digest());
			step.commit(admission, |admission, effect| {
				let (owner, slot) = admission.materialize()?;
				let sequence = effect.sequence();
				slot.publish(sequence, owner);
				Ok(PreparedCoherentProgram {
					job: self,
					sequence,
					report,
					profiles,
				})
			})
		})
	}

	pub(super) fn release_plan(&self, sequence: Sequence) -> Result<()> {
		self.environment
			.step(Operation::ReleasePlan, &[sequence], |step| {
				step.commit((), |(), _| self.plans.remove(sequence))
			})
	}
}

impl<'job> PreparedCoherentProgram<'_, 'job> {
	/// Apply the plan to the current state of any matching register in this job.
	/// The output is frozen during preparation and copied before commitment.
	///
	/// # Errors
	/// Rejects unequal selections, a mismatched or indeterminate register,
	/// a changed numerical configuration or insufficient output storage.
	#[expect(
		clippy::needless_pass_by_ref_mut,
		reason = "Mutating a job-owned register requires an exclusive handle"
	)]
	pub fn run(&self, state: &mut StateVector<'_, 'job>) -> Result<RunOutput> {
		self.job.environment.step(Operation::Run, &[], |step| {
			step.require_equal(&self.sequence.get().to_le_bytes());
			let mut register = state.selected(step)?;
			let mut owner = self.job.plans.borrow_mut(self.sequence)?;
			let run = owner.admit_run(&mut register)?;
			step.commit(run, |run, _| {
				let execute = || run.execute();
				#[cfg(test)]
				let execute = || super::tests::observe_effect(execute);
				execute()
			})
		})
	}

	/// This owner's charge includes its job storage and excludes the register.
	pub const fn preparation_report(&self) -> PreparationReport {
		self.report
	}

	pub const fn prepared_routine_profiles(&self) -> usize {
		self.profiles
	}

	/// Retire this owner and free its reservations before the driver returns.
	///
	/// # Errors
	/// Propagates a rejection of the teardown step.
	pub fn release(self) -> Result<()> {
		self.job.release_plan(self.sequence)
	}
}
