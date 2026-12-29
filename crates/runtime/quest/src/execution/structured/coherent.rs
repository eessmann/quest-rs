//! Local admission and replay of a closed invocation. The enclosing collective
//! step owns agreement, commit and the prepared program's identity.
use super::{
	Error, GateRecipeLibrary, NumericalRunToken, NumericalStamp, Pools, Register, RegisterShape,
	Requests, Reservation, Result, RuntimeResources, checked,
};
use crate::{
	StateVector,
	collective::admission::Partition,
	execution::profiles::{
		PreparedOperations,
		structured::{Backend, matrix},
	},
	preparation::{Admitted, PreparationInputs},
};
use quest_compile::{
	__macro_support::Invocation,
	language::vm::{
		InterpreterLimits, MatrixRequest, RunOutput, RuntimeCause, RuntimeError,
		direct::prepared::{Closed, PreparedDispatch, ProfileOperation},
	},
};

// Every replay lends the same resources to a fresh register.
type Matrix = fn(&mut Backend<'_, '_, StateVector>, MatrixRequest<'_>) -> Result<()>;

struct Plan<'env> {
	source: Invocation,
	dispatch: PreparedDispatch<Closed<Matrix>>,
	operations: PreparedOperations,
	stamp: NumericalStamp<'env>,
	report: crate::PreparationReport,
	output_bytes: usize,
	_reservation: Reservation<'env>,
}

/// Everything needed for agreement, before the first native upload.
pub struct Admission<'env> {
	native: Admitted,
	plan: Plan<'env>,
	_uploads: Reservation<'env>,
}

impl RuntimeResources {
	pub(crate) fn admit_coherent(
		&self,
		source: Invocation,
		dispatch: &PreparedDispatch,
		inputs: &PreparationInputs,
		ranks: usize,
		library: Option<&mut GateRecipeLibrary>,
		mut observe: impl FnMut(ProfileOperation<'_>) -> Result<()>,
	) -> Result<Admission<'_>> {
		let width = checked::width(&source, dispatch)?;
		let mut requests = Requests::new(inputs, width)?.with_library(library);
		checked::charge_source(&mut requests, &source, dispatch)?;
		let partition = Partition::new(width, ranks)?;
		let mut observed = Ok(());
		let handler: Matrix = matrix;
		let closed = dispatch
			.close(
				InterpreterLimits::default(),
				requests.remaining()?,
				Some(handler),
				|operation| {
					if observed.is_ok() {
						observed = partition
							.profile(operation)
							.and_then(|_| observe(operation));
					}
				},
			)
			.map_err(|error| admission_error(&source, error))?;
		observed?;
		requests.scratch(closed.interpreter_bytes())?;
		requests.fixed(
			closed
				.retained_bytes()
				.checked_sub(closed.interpreter_bytes())
				.ok_or(Error::Overflow)?,
		)?;
		let output_bytes = closed.output_storage().ok_or(Error::Overflow)?;
		let operations = PreparedOperations::active(&mut requests, dispatch, &closed)?;
		let native = requests.admit()?;
		let (reservation, uploads) = native.reserve(self)?;
		let stamp = NumericalStamp::new(self, width, &native, inputs, None);
		let report = native.preparation_report();
		Ok(Admission {
			native,
			plan: Plan {
				source,
				dispatch: closed,
				operations,
				report,
				stamp,
				output_bytes,
				_reservation: reservation,
			},
			_uploads: uploads,
		})
	}
}

// The VM cannot have called a backend during admission. Preserve all
// original failure locations and typed causes when attaching source data.
fn admission_error(source: &Invocation, error: RuntimeError<std::convert::Infallible>) -> Error {
	use RuntimeCause as Cause;
	let cause = match error.cause {
		Cause::Backend(never) => match never {},
		Cause::Value(value) => Cause::Value(value),
		Cause::Angle(error) => Cause::Angle(error),
		Cause::MissingInput(name) => Cause::MissingInput(name),
		Cause::UnexpectedInput(name) => Cause::UnexpectedInput(name),
		Cause::InputType(name) => Cause::InputType(name),
		Cause::MissingCapture(index) => Cause::MissingCapture(index),
		Cause::CaptureType(index) => Cause::CaptureType(index),
		Cause::Uninitialized => Cause::Uninitialized,
		Cause::Alias => Cause::Alias,
		Cause::Assertion(message) => Cause::Assertion(message),
		Cause::StepLimit => Cause::StepLimit,
		Cause::FrameLimit => Cause::FrameLimit,
		Cause::StorageLimit => Cause::StorageLimit,
		Cause::DispatchIdExhausted => Cause::DispatchIdExhausted,
		Cause::Allocation => Cause::Allocation,
		Cause::InvalidVerifiedProgram(reason) => Cause::InvalidVerifiedProgram(reason),
		Cause::Unsupported(reason) => return Error::Unsupported(reason),
	};
	let error = RuntimeError {
		cause,
		block: error.block,
		instruction: error.instruction,
		span: error.span,
		completed_measurements: error.completed_measurements,
		completed_resets: error.completed_resets,
		context: error.context,
	};
	let diagnostic = source.diagnostic(&error);
	Error::StructuredExecution(Box::new(super::StructuredExecutionError::new(
		error, diagnostic,
	)))
}

impl<'env> Admission<'env> {
	pub(crate) const fn source(&self) -> &Invocation {
		&self.plan.source
	}

	pub(crate) const fn preparation_report(&self) -> crate::PreparationReport {
		self.plan.report
	}

	pub(crate) fn matrix_pair_ids(&self) -> impl ExactSizeIterator<Item = usize> {
		self.native.matrix_pair_ids()
	}

	pub(crate) const fn output(&self) -> &RunOutput {
		self.plan.dispatch.output()
	}

	pub(crate) fn materialize(self) -> Result<Prepared<'env>> {
		Ok(Prepared {
			pools: self.native.materialize()?,
			plan: self.plan,
		})
	}
}

pub struct Prepared<'env> {
	pools: Pools,
	plan: Plan<'env>,
}

impl<'env> Prepared<'env> {
	pub(crate) const fn preparation_report(&self) -> crate::PreparationReport {
		self.plan.report
	}

	pub(crate) fn prepared_routine_profiles(&self) -> usize {
		self.plan.dispatch.prepared_routine_profiles()
	}

	pub(crate) fn admit_run<'a, 'r>(
		&'a mut self,
		register: &'a mut Register<'r, StateVector>,
	) -> Result<Run<'a, 'env, 'r>> {
		register.require_determinate()?;
		let environment = self.plan.stamp.environment();
		let token = self
			.plan
			.stamp
			.admit_run(RegisterShape::of(register), &environment.fingerprint()?)?;
		let storage = environment.reserve(self.plan.output_bytes)?;
		let output = self.plan.dispatch.output().clone();
		Ok(Run {
			owner: self,
			register,
			token,
			output,
			_storage: storage,
		})
	}
}

pub struct Run<'a, 'env, 'r> {
	owner: &'a mut Prepared<'env>,
	register: &'a mut Register<'r, StateVector>,
	token: NumericalRunToken<'env>,
	output: RunOutput,
	_storage: Reservation<'env>,
}

impl Run<'_, '_, '_> {
	/// The closed caller recomputes previously checked affine expressions
	/// from the same actuals in the same order. Its charged peak covers
	/// one expression at a time. Ancestors retain scalar slots only.
	/// This does not reserve physical memory. A failed Dashu allocation
	/// can still abort a process, including an MPI rank.
	pub(crate) fn execute(self) -> Result<RunOutput> {
		let plan = &mut self.owner.plan;
		plan.stamp
			.verify_token(&self.token, RegisterShape::of(self.register))?;
		self.register.run_admitted(|register| {
			let mut backend = Backend::new(register, &mut plan.operations, &self.owner.pools);
			plan.dispatch.replay(&mut backend).map_err(|error| {
				let diagnostic = plan.source.diagnostic(&error);
				Error::StructuredExecution(Box::new(super::StructuredExecutionError::new(
					error, diagnostic,
				)))
			})?;
			Ok(self.output)
		})
	}
}

#[cfg(test)]
mod tests;
