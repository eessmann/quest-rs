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
	DeploymentKind, DeploymentSnapshot,
	language::vm::{
		InterpreterLimits, MatrixRequest, RunOutput, RuntimeCause, RuntimeError,
		direct::prepared::{AdmissionEvent, Closed, PreparedDispatch, ProfileOperation},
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
struct Pending<'env> {
	native: Admitted,
	plan: Plan<'env>,
	encoded_limit: usize,
	_uploads: Reservation<'env>,
}

mod agreement;
pub(crate) use agreement::Limits;

/// Only the enclosing job can commit this admitted plan. A matching
/// digest by itself gives no access to the plan or its reservations.
pub(crate) struct Admission<'env, S> {
	pending: Pending<'env>,
	digest: [u8; 32],
	profiles: usize,
	slot: S,
}

impl<'env, S> Admission<'env, S> {
	pub(crate) const fn digest(&self) -> &[u8; 32] {
		&self.digest
	}
	pub(crate) const fn preparation_report(&self) -> crate::PreparationReport {
		self.pending.preparation_report()
	}

	pub(crate) const fn prepared_routine_profiles(&self) -> usize {
		self.profiles
	}

	pub(crate) fn materialize(self) -> Result<(Prepared<'env>, S)> {
		Ok((self.pending.materialize()?, self.slot))
	}
}

/// The job reserves a slot before admission. Its owner travels with the
/// admission until the effect installs the prepared plan in that slot.
pub(crate) struct Placement<S> {
	pub(crate) deployment: DeploymentSnapshot,
	pub(crate) rank: usize,
	pub(crate) ranks: usize,
	pub(crate) slot: S,
}

#[derive(Clone, Copy)]
enum Storage {
	#[cfg(test)]
	Standalone(DeploymentSnapshot),
	InSlot(DeploymentSnapshot),
}

impl RuntimeResources {
	pub(crate) fn admit_coherent<'env, S: AsRef<Reservation<'env>>>(
		&'env self,
		source: Invocation,
		dispatch: &PreparedDispatch,
		placement: Placement<S>,
		library: Option<&mut GateRecipeLibrary>,
		limits: Limits,
	) -> Result<Admission<'env, S>> {
		let Placement {
			deployment,
			rank,
			ranks,
			slot,
		} = placement;
		let storage = slot.as_ref();
		if !std::ptr::eq(storage.environment, self) || storage.bytes() < size_of::<Prepared>() {
			return Err(Error::Value("missing coherent plan slot"));
		}
		let caps = self.capabilities();
		// A one-rank job can have a local register even when MPI is enabled.
		if (rank, ranks) != (deployment.rank(), deployment.nodes())
			|| (deployment.distributed() && !caps.distributed)
			|| deployment.gpu() != caps.gpu
			|| deployment.multithreaded() != caps.multithreaded
		{
			return Err(Error::DeploymentMismatch {
				reason: "register differs from the preparing rank group or native configuration",
			});
		}
		let inputs = self.preparation_inputs()?;
		let mut common = agreement::Common::new(&inputs, deployment, limits.work)?;
		let pending = self.close_coherent(
			source,
			dispatch,
			&inputs,
			Storage::InSlot(deployment),
			library,
			|event| common.observe(event),
		)?;
		let (digest, profiles) = common.finish(
			&pending,
			pending.encoded_limit.min(limits.output_bytes),
			inputs.remaining_in(self).available,
		)?;
		Ok(Admission {
			pending,
			digest,
			profiles,
			slot,
		})
	}

	fn close_coherent(
		&self,
		source: Invocation,
		dispatch: &PreparedDispatch,
		inputs: &PreparationInputs,
		storage: Storage,
		library: Option<&mut GateRecipeLibrary>,
		mut observe: impl FnMut(AdmissionEvent<'_>) -> Result<()>,
	) -> Result<Pending<'_>> {
		let width = checked::width(&source, dispatch)?;
		let mut requests = Requests::new(inputs, width)?.with_library(library);
		// An in-slot source has already paid for its inline handles. The
		// remainder of the slot stays unavailable during the source walk.
		let (deployment, closed_handle) = match storage {
			#[cfg(test)]
			Storage::Standalone(deployment) => {
				requests.fixed(checked::INLINE_SOURCE)?;
				(deployment, 0)
			}
			Storage::InSlot(deployment) => {
				(deployment, size_of::<PreparedDispatch<Closed<Matrix>>>())
			}
		};
		if deployment.kind() != DeploymentKind::StateVector || deployment.width() != width {
			return Err(Error::RegisterMismatch);
		}
		checked::charge_source(&mut requests, &source, dispatch)?;
		let remaining = requests.remaining()?;
		let partition = Partition::observed(deployment)?;
		let mut observed = Ok(());
		let handler: Matrix = matrix;
		// close charges its own inline size before the first allocation.
		// Only that operation gets to credit the prepaid size.
		let allowance = remaining
			.checked_add(closed_handle)
			.ok_or(Error::Overflow)?;
		let closed = dispatch
			.close_observed(
				InterpreterLimits::default(),
				allowance,
				Some(handler),
				|event| {
					observed = match event {
						AdmissionEvent::Profile(operation) => {
							partition.profile(operation).and_then(|_| observe(event))
						}
						_ => observe(event),
					};
					if observed.is_ok() {
						std::ops::ControlFlow::Continue(())
					} else {
						std::ops::ControlFlow::Break(())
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
				.and_then(|n| n.checked_sub(closed_handle))
				.ok_or(Error::Overflow)?,
		)?;
		let output_bytes = closed.output_storage().ok_or(Error::Overflow)?;
		// Preserve the v2 encoded-size cutoff after source and output.
		// The encoder streams directly. Only the actual remaining balance
		// after native reservations and pending uploads funds digest scratch.
		let encoded_limit = remaining.checked_sub(output_bytes).ok_or(Error::Budget {
			requested: output_bytes,
			available: remaining,
		})? / 4;
		let operations = PreparedOperations::active(&mut requests, dispatch, &closed)?;
		let native = requests.admit()?;
		let (reservation, uploads) = native.reserve(self)?;
		let stamp = NumericalStamp::new(self, width, &native, inputs, Some(deployment));
		let report = native.preparation_report();
		Ok(Pending {
			native,
			encoded_limit,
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

impl<'env> Pending<'env> {
	const fn source(&self) -> &Invocation {
		&self.plan.source
	}

	const fn preparation_report(&self) -> crate::PreparationReport {
		self.plan.report
	}

	fn matrix_pair_ids(&self) -> impl ExactSizeIterator<Item = usize> {
		self.native.matrix_pair_ids()
	}

	const fn output(&self) -> &RunOutput {
		self.plan.dispatch.output()
	}

	fn materialize(self) -> Result<Prepared<'env>> {
		Ok(Prepared {
			pools: self.native.materialize()?,
			plan: self.plan,
		})
	}
}

pub(crate) struct Prepared<'env> {
	pools: Pools,
	plan: Plan<'env>,
}

impl<'env> Prepared<'env> {
	#[cfg(test)]
	const INLINE_CHARGED: usize =
		checked::INLINE_SOURCE + size_of::<PreparedDispatch<Closed<Matrix>>>();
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

pub(crate) struct Run<'a, 'env, 'r> {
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
