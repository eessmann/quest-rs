//! Preparation for closed, finite stages. A QSVT stage takes each
//! written site once, even when that site invokes a repeated routine.
use crate::{
	Error, Register, Result, StateVector,
	collective::admission::Partition,
	error::StructuredExecutionError,
	execution::profiles::finite::FiniteOperations,
	preparation::{Pools, Requests},
	values::matrix_buffer,
};
use quest_compile::language::{
	SourceMap,
	routine::{BoundInvocation, inspect},
	vm::{
		InterpreterLimits, RuntimeCause, RuntimeError,
		direct::prepared::{CheckedSite, FiniteSite, Progress},
	},
};
use std::borrow::Borrow;

#[derive(Clone, Copy, Default)]
pub struct RoutineWork {
	dispatches: usize,
	steps: usize,
}

impl RoutineWork {
	pub(crate) const fn dispatches(self) -> usize {
		self.dispatches
	}

	fn observe(&mut self, count: usize, visits: Option<usize>) -> Result<()> {
		// A folded multiplicity can exceed usize for a shared profile.
		// Even then an identity contributes zero native dispatches.
		if count != 0 {
			self.dispatches = visits
				.and_then(|n| n.checked_mul(count))
				.and_then(|n| self.dispatches.checked_add(n))
				.ok_or(Error::Overflow)?;
		}
		Ok(())
	}
}

pub struct ClosedCalls {
	calls: FiniteOperations,
	proofs: Vec<CheckedSite<'static>>,
}

impl ClosedCalls {
	pub(crate) fn request(
		requests: &mut Requests<'_>,
		sites: &[impl Borrow<BoundInvocation>],
		ranks: usize,
		mut work: RoutineWork,
	) -> Result<(Self, RoutineWork)> {
		let partition = Partition::new(requests.width(), ranks)?;
		let mut result = Ok(());
		let storage_bytes = requests.remaining()?;
		let mut calls = FiniteOperations::request(requests, sites, |op, visits| {
			if result.is_ok() {
				result = partition.profile(op).and_then(|n| work.observe(n, visits));
			}
		})?;
		result?;
		let count = calls.sites().len();
		requests.fixed(
			count
				.checked_mul(size_of::<CheckedSite<'_>>())
				.ok_or(Error::Overflow)?,
		)?;
		// The immutable enumeration borrows the publication. Copy just the
		// site keys before mutably borrowing its one reusable caller workspace.
		let requested = count
			.checked_mul(size_of::<FiniteSite>())
			.ok_or(Error::Overflow)?;
		let available = requests.remaining()?;
		if requested > available {
			return Err(Error::Budget {
				requested,
				available,
			});
		}
		let mut ordered = matrix_buffer(count)?;
		ordered.extend(calls.sites());
		let mut proofs = matrix_buffer(count)?;
		let mut steps = 0;
		for (instruction, (site, call)) in ordered.into_iter().zip(sites).enumerate() {
			let progress = Progress {
				context: &[],
				instruction,
				span: None,
				steps,
				completed_measurements: 0,
				completed_resets: 0,
			};
			// Stored QSVT has no interpreter step ceiling. Charge only the
			// actual checked caller work, including fixed powers. The VM's
			// scratch has already been admitted in the requests ledger.
			let limits = InterpreterLimits {
				steps: usize::MAX,
				call_frames: inspect::invocation(call.borrow().symbolic()).call_frames(),
				storage_bytes,
			};
			let proof = calls
				.check(site, progress, limits)
				.map_err(admission_error)?;
			steps = proof.steps();
			proofs.push(proof);
		}
		work.steps = work.steps.checked_add(steps).ok_or(Error::Overflow)?;
		Ok((Self { calls, proofs }, work))
	}

	pub(crate) fn prepared_routine_profiles(&self) -> usize {
		self.calls.prepared_routine_profiles()
	}

	/// Execute in written order under the enclosing region's numerical
	/// token and register guard. Every binding path was checked before
	/// commitment. The caller recomputes one affine expression at a time
	/// in the precharged peak. Ancestors keep only their scalar values,
	/// so neither fixed powers nor repeated visits grow live Dashu storage.
	/// Budgeting the peak does not reserve physical memory. Allocation
	/// failure can still abort the process, including an MPI rank.
	pub(crate) fn execute(
		&mut self,
		register: &mut Register<'_, StateVector>,
		pools: &Pools,
	) -> Result<()> {
		for proof in &self.proofs {
			self.calls
				.run_checked(proof, register, pools)
				.map_err(execution_error)?;
		}
		Ok(())
	}
}

fn admission_error(error: RuntimeError<std::convert::Infallible>) -> Error {
	// At usize::MAX only unrepresentable work can exhaust the caller's
	// step allowance. Keep arithmetic failures and their locations intact.
	let cause = match error.cause {
		RuntimeCause::StepLimit => return Error::Overflow,
		RuntimeCause::Angle(error) => RuntimeCause::Angle(error),
		RuntimeCause::Value(value) => RuntimeCause::Value(value),
		RuntimeCause::StorageLimit => RuntimeCause::StorageLimit,
		_ => {
			return quest_compile::LanguageError::Diagnostic(Box::new(
				error.diagnostic(&SourceMap::default()),
			))
			.into();
		}
	};
	execution_error(RuntimeError {
		cause,
		block: error.block,
		instruction: error.instruction,
		span: error.span,
		completed_measurements: error.completed_measurements,
		completed_resets: error.completed_resets,
		context: error.context,
	})
}

fn execution_error(error: RuntimeError<Error>) -> Error {
	let diagnostic = error.diagnostic(&SourceMap::default());
	Error::StructuredExecution(Box::new(StructuredExecutionError::new(error, diagnostic)))
}

#[cfg(test)]
pub use tests::committed;
#[cfg(test)]
mod tests;
