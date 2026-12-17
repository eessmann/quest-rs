//! Coherent QSVT on a borrowed MPI subgroup.
//!
//! Every operation is called in the same order on all participating ranks. Results expose masses and collective
//! conditioning; they never gather or export a distributed state.
use super::hadamard::{AdmittedOverlap, MissingVector, SuppliedVector};
use super::{
	AdmittedTransform, Error, MassObservation, MissingTransform, Result, SuppliedTransform,
	ValidatedTransform,
};
use crate::collective::{
	CollectiveEnvironment, CollectiveRegister, ExecutionContext, NativeRegister, Operation,
	Sequence, Step,
};
use crate::{Complex64, error::BackendResult};
mod payload;

/// Supply an admitted transform before requesting native preparation.
/// ```compile_fail
/// # fn f(env: &quest::collective::CollectiveEnvironment<'_, '_>) {
/// env.qsvt().prepare();
/// # }
/// ```
pub struct PreparationBuilder<'env, 'comm, 'runtime, T = MissingTransform> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	transform: T,
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	#[must_use]
	pub const fn qsvt(&self) -> PreparationBuilder<'_, 'comm, 'runtime> {
		PreparationBuilder {
			environment: self,
			transform: MissingTransform,
		}
	}
}
impl<'env, 'comm, 'runtime> PreparationBuilder<'env, 'comm, 'runtime> {
	#[must_use]
	pub const fn transform(
		self,
		transform: ValidatedTransform,
	) -> PreparationBuilder<'env, 'comm, 'runtime, SuppliedTransform> {
		PreparationBuilder {
			environment: self.environment,
			transform: SuppliedTransform(transform),
		}
	}
}
impl<'env, 'comm, 'runtime> PreparationBuilder<'env, 'comm, 'runtime, SuppliedTransform> {
	/// Compare complete transform values and allocation topology, then admit all
	/// programs and projectors before any rank enters native materialization.
	/// # Errors
	/// Rejects differing transforms, insufficient per-rank dense-operation capacity,
	/// or any rank's admission failure. Add idle operand qubits to accommodate
	/// dense operations that exceed the native communication buffer.
	pub fn prepare(self) -> Result<PreparedTransform<'env, 'comm, 'runtime>> {
		let env = self.environment;
		env.step(Operation::QsvtPrepareTransform, &[], |step| {
			compare(step, env, &self.transform.0, None)?;
			capacity(&self.transform.0, step.ranks())?;
			// Every rank admits over one agreed fingerprint.
			let inputs = env.resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			let admission = AdmittedTransform::new(&env.resources, self.transform.0, &inputs)?;
			step.commit(admission, |admission, effect| {
				Ok(PreparedTransform {
					environment: env,
					inner: admission.materialize()?,
					id: effect.sequence(),
				})
			})
		})
	}
	#[must_use]
	pub fn overlap(self) -> OverlapBuilder<'env, 'comm, 'runtime> {
		OverlapBuilder {
			environment: self.environment,
			transform: self.transform.0,
			input: MissingVector,
			reference: MissingVector,
		}
	}
}
/// Native resources borrow the collective environment and remain thread bound.
/// ```compile_fail
/// # fn f(comm: &quest::collective::MpiCommunicator<'_>, transform: quest::qsvt::model::ValidatedTransform) -> Result<(), Box<dyn std::error::Error>> {
/// let prepared = {
///     let env = quest::collective::CollectiveEnvironment::builder(comm).build()?;
///     env.qsvt().transform(transform).prepare()?
/// };
/// let _ = prepared.transform();
/// # Ok(()) }
/// ```
pub struct PreparedTransform<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	inner: super::PreparedTransform<'env>,
	id: Sequence,
}
impl<'env, 'comm, 'runtime> PreparedTransform<'env, 'comm, 'runtime> {
	#[must_use]
	pub const fn transform(&self) -> &ValidatedTransform {
		self.inner.transform()
	}
	/// Which prepared transform runs on which register is a common input.
	/// # Errors
	/// Rejects inconsistent invocation identities or register admission on any rank.
	pub fn run<'prepared, 'register>(
		&'prepared mut self,
		register: &'register mut CollectiveRegister<'env, 'comm, 'runtime>,
	) -> Result<ExecutionResult<'prepared, 'register, 'env, 'comm, 'runtime>> {
		let environment = self.environment;
		let mass = environment.step(Operation::QsvtRun, &[], |step| {
			step.require_equal(&self.id.get().to_le_bytes());
			step.require_equal(&register.id.get().to_le_bytes());
			let token = self.inner.admit_run(register.shape())?;
			step.commit(token, |token, _| {
				let result = self.inner.run_admitted(&mut register.inner, &token)?;
				let mass = result.mass();
				let _ = result.release();
				Ok::<_, Error>(mass)
			})
		})?;
		Ok(ExecutionResult {
			register,
			prepared: self,
			mass,
		})
	}
}
/// Exclusive capability tied to this register and prepared transform. Releasing
/// it returns the collective register wrapper, never a local native register.
/// ```compile_fail
/// # fn f<'e,'c,'r>(p: &mut quest::qsvt::collective::PreparedTransform<'e,'c,'r>, r: &mut quest::collective::CollectiveRegister<'e,'c,'r>) {
/// let result = p.run(r).unwrap();
/// r.init_zero().unwrap();
/// result.condition().unwrap();
/// # }
/// ```
pub struct ExecutionResult<'prepared, 'register, 'env, 'comm, 'runtime> {
	register: &'register mut CollectiveRegister<'env, 'comm, 'runtime>,
	prepared: &'prepared PreparedTransform<'env, 'comm, 'runtime>,
	mass: MassObservation,
}
impl<'prepared, 'register, 'env, 'comm, 'runtime>
	ExecutionResult<'prepared, 'register, 'env, 'comm, 'runtime>
{
	#[must_use]
	pub const fn mass(&self) -> MassObservation {
		self.mass
	}
	#[must_use]
	pub const fn release(self) -> &'register mut CollectiveRegister<'env, 'comm, 'runtime> {
		self.register
	}
	/// # Errors
	/// Rejects mismatched operation order and zero or nonfinite retained mass.
	pub fn condition(
		self,
	) -> Result<ConditionedResult<'prepared, 'register, 'env, 'comm, 'runtime>> {
		let environment = self.prepared.environment;
		let register = &mut *self.register;
		environment.step(Operation::QsvtCondition, &[register.id], |step| {
			step.require_equal(&self.prepared.id.get().to_le_bytes());
			if !(self.mass.retained() > 0.0 && self.mass.retained().is_finite()) {
				return Err(Error::ZeroSuccess);
			}
			step.commit((), |(), _| {
				Ok::<_, Error>(
					quest_sys::set_qureg_to_renormalized(register.inner.pin())
						.context("conditioning collective QSVT result")?,
				)
			})
		})?;
		Ok(ConditionedResult { inner: self })
	}
}
pub struct ConditionedResult<'prepared, 'register, 'env, 'comm, 'runtime> {
	inner: ExecutionResult<'prepared, 'register, 'env, 'comm, 'runtime>,
}
impl<'register, 'env, 'comm, 'runtime> ConditionedResult<'_, 'register, 'env, 'comm, 'runtime> {
	#[must_use]
	pub const fn mass(&self) -> MassObservation {
		self.inner.mass
	}
	#[must_use]
	pub const fn register(&self) -> &CollectiveRegister<'env, 'comm, 'runtime> {
		self.inner.register
	}
	#[must_use]
	pub const fn release(self) -> &'register mut CollectiveRegister<'env, 'comm, 'runtime> {
		self.inner.register
	}
}
pub struct OverlapBuilder<'env, 'comm, 'runtime, I = MissingVector, R = MissingVector> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	transform: ValidatedTransform,
	input: I,
	reference: R,
}
impl<'env, 'comm, 'runtime, R> OverlapBuilder<'env, 'comm, 'runtime, MissingVector, R> {
	#[must_use]
	pub fn input(
		self,
		input: Vec<Complex64>,
	) -> OverlapBuilder<'env, 'comm, 'runtime, SuppliedVector, R> {
		OverlapBuilder {
			environment: self.environment,
			transform: self.transform,
			input: SuppliedVector(input),
			reference: self.reference,
		}
	}
}
impl<'env, 'comm, 'runtime, I> OverlapBuilder<'env, 'comm, 'runtime, I, MissingVector> {
	#[must_use]
	pub fn reference(
		self,
		reference: Vec<Complex64>,
	) -> OverlapBuilder<'env, 'comm, 'runtime, I, SuppliedVector> {
		OverlapBuilder {
			environment: self.environment,
			transform: self.transform,
			input: self.input,
			reference: SuppliedVector(reference),
		}
	}
}
impl<'env, 'comm, 'runtime> OverlapBuilder<'env, 'comm, 'runtime, SuppliedVector, SuppliedVector> {
	/// # Errors
	/// Rejects inconsistent transforms/vectors, invalid unit vectors, widths or budgets on any rank.
	/// The three internal registers include `log2(ranks)` idle high qubits so
	/// controlled dense matrices fit each rank's native communication buffer.
	/// Their complete storage is included in aggregate admission.
	pub fn prepare(self) -> Result<PreparedOverlap<'env, 'comm, 'runtime>> {
		let env = self.environment;
		env.step(Operation::QsvtPrepareOverlap, &[], |step| {
			compare(
				step,
				env,
				&self.transform,
				Some((&self.input.0, &self.reference.0)),
			)?;
			let inputs = env.resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			let admission = AdmittedOverlap::with_padding(
				&env.resources,
				self.transform,
				&self.input.0,
				&self.reference.0,
				rank_bits(step.ranks())?,
				&inputs,
			)?;
			step.commit(admission, |admission, effect| {
				Ok(PreparedOverlap {
					environment: env,
					id: effect.sequence(),
					inner: admission.materialize()?,
				})
			})
		})
	}
}
pub struct PreparedOverlap<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	id: Sequence,
	inner: super::PreparedOverlap<'env>,
}
impl PreparedOverlap<'_, '_, '_> {
	#[must_use]
	pub const fn transform(&self) -> &ValidatedTransform {
		self.inner.transform()
	}
	/// # Errors
	/// Rejects inconsistent invocation or changed admission before native entry.
	pub fn run(&mut self) -> Result<super::OverlapObservation> {
		let environment = self.environment;
		environment.step(Operation::QsvtRunOverlap, &[self.id], |step| {
			let token = self.inner.admit_run()?;
			step.commit(token, |token, _| self.inner.run_admitted(&token))
		})
	}
}
/// The transform (and vectors) are common inputs, compared by digest.
fn compare(
	step: &mut Step<'_, CollectiveEnvironment<'_, '_>>,
	env: &CollectiveEnvironment<'_, '_>,
	transform: &ValidatedTransform,
	vectors: Option<(&[Complex64], &[Complex64])>,
) -> Result<()> {
	let limit = env
		.resources
		.memory_budget()
		.bytes()
		.saturating_sub(env.resources.allocated_bytes());
	let bytes = payload::encode(
		transform,
		vectors,
		&env.resources,
		limit,
		if vectors.is_some() {
			rank_bits(step.ranks())?
		} else {
			0
		},
	)?;
	let _storage = env.resources.reserve(bytes.len())?;
	step.require_equal(&bytes);
	Ok(())
}

fn rank_bits(ranks: usize) -> crate::Result<usize> {
	usize::try_from(ranks.checked_ilog2().ok_or(crate::Error::Overflow)?)
		.map_err(|_| crate::Error::Overflow)
}
fn capacity(transform: &ValidatedTransform, ranks: usize) -> crate::Result<()> {
	let local = transform
		.operands()
		.num_qubits()
		.checked_sub(rank_bits(ranks)?)
		.ok_or(crate::Error::Value(
			"QSVT state has fewer amplitudes than ranks",
		))?;
	for p in [Some(transform.main()), transform.continuation()]
		.into_iter()
		.flatten()
	{
		for instruction in super::plan(p)?.instructions() {
			check_operation(instruction.operation(), 0, local, 0)?;
		}
	}
	for projection in [
		Some(transform.input()),
		transform.bridge(),
		Some(transform.output()),
	]
	.into_iter()
	.flatten()
	{
		// Coordinates always use a projector/diagonal. An admitted isometry uses
		// a dense canonical VV† even if its entries happen to be sparse.
		let dense = match projection.space() {
			quest_qsvt::ProjectionSpace::Left(s) => !s.is_coordinate_space(),
			quest_qsvt::ProjectionSpace::Right(s) => !s.is_coordinate_space(),
			quest_qsvt::ProjectionSpace::Joint { left, right } => {
				!left.is_coordinate_space() || !right.is_coordinate_space()
			}
		};
		if dense && projection.targets().len().max(1) > local {
			return Err(crate::Error::Value(
				"dense QSVT projection exceeds per-rank communication capacity; supply idle operand qubits",
			));
		}
	}
	Ok(())
}
fn check_operation(
	operation: &quest_compile::Operation,
	inherited: usize,
	local: usize,
	depth: usize,
) -> crate::Result<()> {
	if depth > 64 {
		return Err(crate::Error::Value("QSVT oracle nesting limit"));
	}
	match operation {
		quest_compile::Operation::Numerical {
			matrix,
			targets,
			controls,
		} if !matrix.is_diagonal() => {
			let count = targets
				.len()
				.checked_add(controls.len())
				.and_then(|n| n.checked_add(inherited))
				.ok_or(crate::Error::Overflow)?
				.max(1);
			if count > local {
				return Err(crate::Error::Value(
					"dense QSVT operation exceeds per-rank communication capacity; supply idle operand qubits",
				));
			}
		}
		quest_compile::Operation::Oracle {
			fragment, controls, ..
		} => {
			let inherited = inherited
				.checked_add(controls.len())
				.ok_or(crate::Error::Overflow)?;
			for operation in fragment.operations() {
				check_operation(operation, inherited, local, depth.saturating_add(1))?;
			}
		}
		_ => {}
	}
	Ok(())
}
