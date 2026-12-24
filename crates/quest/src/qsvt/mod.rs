//! Prepared QSVT execution with explicit projection and consuming conditioning.
//!
//! Preparation freezes binary64 native resources. It performs no certification
//! or multiprecision calculation. Bounds on the mathematical transform remain
//! separate from floating point execution observations.
//!
//! A result exclusively borrows its register. Copying its mass observations
//! cannot authorize conditioning after the register has been released.
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod amplitude_preparation;
mod continuation;
mod hadamard;
pub mod matching;
pub mod matching_lcu;
mod payload;
#[cfg(all(feature = "qsvt-io", quest_native_mpi))]
pub mod persisted_matching;
mod projection;
pub mod replay_native;
mod reporting;
pub mod source_transform;
mod stages;
#[cfg(all(feature = "mpi", quest_native_mpi))]
use crate::collective::CollectiveEnvironment;
use crate::{
	Complex64, Environment, Register, StateVector,
	collective::{ExecutionContext, NativeRegister, Operation, Sequence},
	environment::Reservation,
	error::BackendResult,
	preparation::RunToken,
	values::bytes_for,
};
use faer::Mat;
pub use hadamard::{OverlapBuilder, OverlapObservation, PreparedOverlap};
pub use quest_qsvt as model;
use quest_qsvt::encoding::Projection;
use quest_qsvt::transform::ValidatedTransform;
pub use reporting::NativeDispatchReport;
use stages::{AdmittedStages, Plans, PreparedStages};
use std::ops::Div;

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
	#[error(transparent)]
	Runtime(#[from] crate::Error),
	#[error(transparent)]
	Model(#[from] quest_qsvt::Error),
	#[error("QSVT {stage:?} failed after {completed_stages} completed stages: {source}")]
	Execution {
		stage: Stage,
		completed_stages: usize,
		#[source]
		source: crate::Error,
	},
	#[error("conditioning requires strictly positive finite retained mass")]
	ZeroSuccess,
	/// One component of an apply's execution envelope is above the owner's ceiling.
	#[error("execution envelope: {component} {required} exceeds the ceiling {ceiling}")]
	Ceiling {
		component: &'static str,
		required: usize,
		ceiling: usize,
	},
}
/// A collective step's rejection arrives through the runtime error it belongs to.
impl From<crate::collective::Rejection> for Error {
	fn from(rejection: crate::collective::Rejection) -> Self {
		Self::Runtime(rejection.into())
	}
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
	InputProjection,
	Main,
	BridgeProjection,
	Continuation,
	OutputProjection,
	Readout,
}
#[derive(Debug)]
pub struct MissingTransform;
#[derive(Debug)]
pub struct SuppliedTransform(ValidatedTransform);
/// A transform to prepare on one execution context, `C`: a plain [`Environment`], or a
/// `CollectiveEnvironment` over MPI.
///
/// Required transform and native environment precede preparation.
/// ```compile_fail,E0599
/// # fn f(env: &quest::Environment) {
/// env.qsvt().prepare();
/// # }
/// ```
pub struct PreparationBuilder<'env, C, T = MissingTransform> {
	environment: &'env C,
	transform: T,
}
impl Environment {
	#[must_use]
	pub const fn qsvt(&self) -> PreparationBuilder<'_, Self> {
		PreparationBuilder {
			environment: self,
			transform: MissingTransform,
		}
	}
}
/// Every rank makes the same calls in the same order. Results expose masses and
/// conditioning; they never gather or export a distributed state.
#[cfg(all(feature = "mpi", quest_native_mpi))]
impl CollectiveEnvironment<'_, '_> {
	#[must_use]
	pub const fn qsvt(&self) -> PreparationBuilder<'_, Self> {
		PreparationBuilder {
			environment: self,
			transform: MissingTransform,
		}
	}
}
impl<'env, C> PreparationBuilder<'env, C> {
	#[must_use]
	pub const fn transform(
		self,
		transform: ValidatedTransform,
	) -> PreparationBuilder<'env, C, SuppliedTransform> {
		PreparationBuilder {
			environment: self.environment,
			transform: SuppliedTransform(transform),
		}
	}
}
impl<'env, C: ExecutionContext> PreparationBuilder<'env, C, SuppliedTransform> {
	/// Lower the circuits, validate the projections and reserve the aggregate budget,
	/// then allocate transactionally: one collective step. A failure drops every native
	/// object already made.
	/// # Errors
	/// A rejection: transforms or numerical configurations that differ between ranks,
	/// unsupported instructions, invalid projections, the memory budget, or a dense
	/// operation that a rank's partition cannot hold (add idle operand qubits to
	/// accommodate it). On a single process also a native allocation or transfer
	/// failure; under MPI that is a job abort.
	pub fn prepare(self) -> Result<PreparedTransform<'env, C>> {
		let environment = self.environment;
		let transform = self.transform.0;
		environment.step(Operation::QsvtPrepareTransform, &[], |step| {
			let resources = environment.resources();
			let plans = Plans::lower(&transform, plan)?;
			// Every rank admits over one agreed fingerprint.
			let inputs = resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			payload::require_equal(step, resources, &transform, &plans, None)?;
			let stages =
				AdmittedStages::admit(resources, &transform, plans, step.ranks(), &inputs, false)?;
			stages.agree_matrix_pairs(step);
			step.commit((stages, transform), |(stages, transform), effect| {
				Ok(PreparedTransform {
					environment,
					id: effect.sequence(),
					stages: stages.materialize()?,
					transform,
				})
			})
		})
	}
}
fn plan(program: &quest_compile::BoundRegion) -> crate::Result<quest_compile::RegionPlan> {
	Ok(program.clone().plan()?)
}
/// Environment-bound native matrices and scratch, reusable for successive states.
///
/// ```compile_fail,E0597
/// # fn f(transform: quest::qsvt::model::transform::ValidatedTransform) -> Result<(), Box<dyn std::error::Error>> {
/// let prepared = {
///     let env = quest::Environment::builder().build()?;
///     env.qsvt().transform(transform).prepare()?
/// };
/// let _ = prepared.transform();
/// # Ok(()) }
/// ```
pub struct PreparedTransform<'env, C> {
	environment: &'env C,
	id: Sequence,
	stages: PreparedStages<'env>,
	transform: ValidatedTransform,
}
impl<'env, C: ExecutionContext> PreparedTransform<'env, C> {
	#[must_use]
	pub const fn transform(&self) -> &ValidatedTransform {
		&self.transform
	}
	/// Run projection → main → optional bridge/continuation → output projection, in one
	/// collective step. Input need not be normalized; recorded masses are absolute
	/// squared norms. No numerical payload or native matrix is constructed here.
	/// # Errors
	/// A rejection: a register of another environment or width, a changed numerical
	/// configuration, or a different transform or register on another rank. On a single
	/// process also the completed stage prefix and its native failure; under MPI that is
	/// a job abort.
	pub fn run<'prepared, 'register>(
		&'prepared mut self,
		register: &'register mut C::Register<'env>,
	) -> Result<ExecutionResult<'prepared, 'register, 'env, C>> {
		let environment = self.environment;
		let mass = environment.step(Operation::QsvtRun, &[], |step| {
			step.require_equal(&self.id.get().to_le_bytes());
			step.require_equal(&register.identity().map_or(0, Sequence::get).to_le_bytes());
			let token = self.stages.admit_run(register.shape())?;
			step.commit(token, |token, effect| {
				run_stages(&mut self.stages, effect.register(register), &token)
			})
		})?;
		Ok(ExecutionResult {
			register,
			prepared: self,
			mass,
		})
	}
}
fn run_stages(
	stages: &mut PreparedStages<'_>,
	register: &mut Register<'_, StateVector>,
	token: &RunToken<'_>,
) -> Result<MassObservation> {
	let initial = valid_mass(register.total_probability()?)?;
	let mut completed = 0usize;
	stages
		.input
		.apply(register)
		.map_err(|source| at(Stage::InputProjection, completed, source))?;
	let input = valid_mass(
		register
			.total_probability()
			.map_err(|source| at(Stage::InputProjection, completed, source))?,
	)?;
	completed = completed.saturating_add(1);
	stages
		.main
		.run_admitted(register, token)
		.map_err(|source| at(Stage::Main, completed, source))?;
	completed = completed.saturating_add(1);
	let bridge = if let Some(projection) = stages.continuation.bridge() {
		projection
			.apply(register)
			.map_err(|source| at(Stage::BridgeProjection, completed, source))?;
		let mass = valid_mass(
			register
				.total_probability()
				.map_err(|source| at(Stage::BridgeProjection, completed, source))?,
		)?;
		completed = completed.saturating_add(1);
		Some(mass)
	} else {
		None
	};
	if let Some(program) = stages.continuation.program_mut() {
		program
			.run_admitted(register, token)
			.map_err(|source| at(Stage::Continuation, completed, source))?;
		completed = completed.saturating_add(1);
	}
	stages
		.output
		.apply(register)
		.map_err(|source| at(Stage::OutputProjection, completed, source))?;
	let retained = valid_mass(
		register
			.total_probability()
			.map_err(|source| at(Stage::OutputProjection, completed, source))?,
	)?;
	Ok(MassObservation {
		initial,
		input,
		bridge,
		retained,
		dispatches: stages.dispatches,
	})
}
const fn at(stage: Stage, completed_stages: usize, source: crate::Error) -> Error {
	Error::Execution {
		stage,
		completed_stages,
		source,
	}
}
fn valid_mass(value: f64) -> Result<f64> {
	if value.is_finite() && value >= 0.0 {
		Ok(value)
	} else {
		Err(crate::Error::Value("nonfinite or negative squared norm").into())
	}
}
/// Numerical observations, never a mathematical error certificate or permission to condition.
#[derive(Debug, Clone, Copy)]
pub struct MassObservation {
	initial: f64,
	input: f64,
	bridge: Option<f64>,
	retained: f64,
	dispatches: NativeDispatchReport,
}
impl MassObservation {
	/// Native API calls in the successful run; see [`NativeDispatchReport`] for scope.
	#[must_use]
	pub const fn native_dispatches(self) -> NativeDispatchReport {
		self.dispatches
	}
	#[must_use]
	pub const fn initial(self) -> f64 {
		self.initial
	}
	#[must_use]
	pub const fn input(self) -> f64 {
		self.input
	}
	#[must_use]
	pub const fn bridge(self) -> Option<f64> {
		self.bridge
	}
	#[must_use]
	pub const fn retained(self) -> f64 {
		self.retained
	}
	#[must_use]
	pub fn relative_success(self) -> Option<f64> {
		(self.initial > 0.0).then(|| self.retained.div(self.initial))
	}
}
/// Exclusive capability for this exact postselection result, tied to its register and its
/// prepared transform.
/// ```compile_fail,E0499
/// # fn f<'env>(prepared: &mut quest::qsvt::PreparedTransform<'env, quest::Environment>, register: &mut quest::Register<'env, quest::StateVector>) -> Result<(), Box<dyn std::error::Error>> {
/// let result = prepared.run(register)?;
/// register.init_zero()?;
/// result.condition()?;
/// # Ok(()) }
/// ```
/// ```compile_fail,E0599
/// # fn f(result: quest::qsvt::ExecutionResult<'_, '_, '_, quest::Environment>) -> Result<(), Box<dyn std::error::Error>> {
/// let mass = result.mass();
/// result.release();
/// mass.condition()?;
/// # Ok(()) }
/// ```
pub struct ExecutionResult<'prepared, 'register, 'env, C: ExecutionContext + 'env> {
	register: &'register mut C::Register<'env>,
	prepared: &'prepared PreparedTransform<'env, C>,
	mass: MassObservation,
}
impl<'prepared, 'register, 'env, C: ExecutionContext>
	ExecutionResult<'prepared, 'register, 'env, C>
{
	#[must_use]
	pub const fn mass(&self) -> MassObservation {
		self.mass
	}
	/// Release without normalization, preserving every subnormalized amplitude.
	#[must_use]
	pub const fn release(self) -> &'register mut C::Register<'env> {
		self.register
	}
	/// Consume the exclusive result and normalize the still-borrowed state, in one
	/// collective step.
	/// # Errors
	/// A rejection: zero or nonfinite retained mass, or a result of a different
	/// transform on another rank. On a single process also a native renormalization
	/// failure; under MPI that is a job abort.
	pub fn condition(self) -> Result<ConditionedResult<'prepared, 'register, 'env, C>> {
		let register = &mut *self.register;
		let touched = register.identity();
		self.prepared
			.environment
			.step(Operation::QsvtCondition, touched.as_slice(), |step| {
				step.require_equal(&self.prepared.id.get().to_le_bytes());
				if !(self.mass.retained > 0.0 && self.mass.retained.is_finite()) {
					return Err(Error::ZeroSuccess);
				}
				step.commit((), |(), effect| {
					Ok::<_, Error>(
						quest_sys::set_qureg_to_renormalized(effect.register(register).pin())
							.context("conditioning QSVT result")?,
					)
				})
			})?;
		Ok(ConditionedResult { inner: self })
	}
}
/// Reads of the whole state, which only a single process holds.
impl ExecutionResult<'_, '_, '_, Environment> {
	/// Read an independent owned logical vector; native storage remains subnormalized.
	/// # Errors
	/// Rejects allocation budgets, invalid native state or failed state transfer.
	pub fn logical_snapshot(&self) -> Result<Mat<Complex64>> {
		decode(self.register, self.prepared.transform.output())
	}
	/// Read the full postselected physical register before conditioning.
	/// # Errors
	/// Rejects allocation budgets, invalid native state or failed state transfer.
	pub fn physical_snapshot(&self) -> Result<Mat<Complex64>> {
		Ok(self.register.snapshot()?)
	}
}
pub struct ConditionedResult<'prepared, 'register, 'env, C: ExecutionContext + 'env> {
	inner: ExecutionResult<'prepared, 'register, 'env, C>,
}
impl<'register, 'env, C: ExecutionContext> ConditionedResult<'_, 'register, 'env, C> {
	#[must_use]
	pub const fn mass(&self) -> MassObservation {
		self.inner.mass
	}
	#[must_use]
	pub const fn register(&self) -> &C::Register<'env> {
		self.inner.register
	}
	#[must_use]
	pub const fn release(self) -> &'register mut C::Register<'env> {
		self.inner.register
	}
}
impl ConditionedResult<'_, '_, '_, Environment> {
	/// # Errors
	/// Rejects allocation budgets and native transfer failure.
	pub fn logical_snapshot(&self) -> Result<Mat<Complex64>> {
		self.inner.logical_snapshot()
	}
}
fn decode(register: &Register<'_, StateVector>, projection: &Projection) -> Result<Mat<Complex64>> {
	if projection.space().is_coordinate_space() {
		let dimension = projection.logical_dimension();
		let _reservation = register.resources().reserve(bytes_for(dimension, 3)?)?;
		let mut result = crate::register::matrix(dimension, 1)?;
		let mut base = 0usize;
		for control in projection.controls() {
			if control.value {
				base |= physical_bit(control.qubit)?;
			}
		}
		for row in 0..dimension {
			let local = projection
				.space()
				.coordinate_at(row)
				.ok_or(crate::Error::Value("projection coordinate"))?;
			let mut physical = base;
			for (bit, &target) in projection.targets().iter().enumerate() {
				if local & physical_bit(bit)? != 0 {
					physical |= physical_bit(target)?;
				}
			}
			result[(row, 0)] = register.amplitude(physical)?;
		}
		return Ok(result);
	}
	let entries = register
		.dimension()
		.checked_mul(projection.logical_dimension())
		.ok_or(crate::Error::Overflow)?;
	let bytes = bytes_for(
		entries
			.checked_add(register.dimension())
			.ok_or(crate::Error::Overflow)?,
		3,
	)?;
	let _reservation: Reservation<'_> = register.resources().reserve(bytes)?;
	let policy = model::NumericalPolicy { max_bytes: bytes };
	// Export is an explicit cold operation. Neither preparation nor execution
	// needs a full-register isometry or full-state host snapshot.
	let basis = projection.materialize_isometry(register.num_qubits().get(), policy)?;
	let state = register.snapshot()?;
	let mut result = crate::register::matrix(basis.ncols(), 1)?;
	faer::linalg::matmul::matmul(
		result.as_mut(),
		faer::Accum::Replace,
		basis.adjoint(),
		state.as_ref(),
		Complex64::new(1.0, 0.0),
		faer::Par::Seq,
	);
	Ok(result)
}

fn physical_bit(position: usize) -> Result<usize> {
	1usize
		.checked_shl(u32::try_from(position).map_err(|_| crate::Error::Overflow)?)
		.ok_or(Error::Runtime(crate::Error::Overflow))
}
