//! Hadamard observations with a reusable reference, working state and scratch.
use super::{
	NativeDispatchReport, PreparationBuilder, Result, SuppliedTransform, payload,
	projection::PreparedProjection,
	stages::{AdmittedStages, Plans, PreparedStages, rank_bits},
};
use crate::{
	Complex64, QubitCount, Register, StateVector,
	collective::{ExecutionContext, Operation, Sequence},
	environment::{Reservation, RuntimeResources},
	error::BackendResult,
	preparation::{NumericalRunToken, RegisterShape},
	values::{bytes_for, reserve_vec},
};
use quest_compile::{Control, ControlState, OracleFragment, QuantumRegionBuilder};
use quest_qsvt::transform::ValidatedTransform;
use std::ops::{Add, Div, Mul, Sub};

pub struct MissingVector;
pub struct SuppliedVector(Vec<Complex64>);
/// Supply both ordered logical vectors before preparing the experiment.
pub struct OverlapBuilder<'env, C, I = MissingVector, R = MissingVector> {
	environment: &'env C,
	transform: ValidatedTransform,
	input: I,
	reference: R,
}
impl<'env, C> PreparationBuilder<'env, C, SuppliedTransform> {
	#[must_use]
	pub fn overlap(self) -> OverlapBuilder<'env, C> {
		OverlapBuilder {
			environment: self.environment,
			transform: self.transform.0,
			input: MissingVector,
			reference: MissingVector,
		}
	}
}
impl<'env, C, R> OverlapBuilder<'env, C, MissingVector, R> {
	#[must_use]
	pub fn input(self, input: Vec<Complex64>) -> OverlapBuilder<'env, C, SuppliedVector, R> {
		OverlapBuilder {
			environment: self.environment,
			transform: self.transform,
			input: SuppliedVector(input),
			reference: self.reference,
		}
	}
}
impl<'env, C, I> OverlapBuilder<'env, C, I, MissingVector> {
	#[must_use]
	pub fn reference(
		self,
		reference: Vec<Complex64>,
	) -> OverlapBuilder<'env, C, I, SuppliedVector> {
		OverlapBuilder {
			environment: self.environment,
			transform: self.transform,
			input: self.input,
			reference: SuppliedVector(reference),
		}
	}
}
impl<'env, C: ExecutionContext> OverlapBuilder<'env, C, SuppliedVector, SuppliedVector> {
	/// Freeze all input data and prepare the controlled main and continuation circuits,
	/// in one collective step.
	///
	/// The three internal registers include `log2(ranks)` idle high qubits, so that
	/// controlled dense matrices fit each rank's partition. Their complete storage is
	/// part of the aggregate admission.
	/// # Errors
	/// A rejection: transforms, vectors or numerical configurations that differ between
	/// ranks, vector dimensions or norms, unsupported instructions or the memory budget.
	/// On a single process also a native allocation or transfer failure; under MPI that
	/// is a job abort.
	pub fn prepare(self) -> Result<PreparedOverlap<'env, C>> {
		let Self {
			environment,
			transform,
			input: SuppliedVector(input),
			reference: SuppliedVector(reference),
		} = self;
		environment.step(Operation::QsvtPrepareOverlap, &[], |step| {
			let resources = environment.resources();
			let width = transform.operands().num_qubits();
			let padding = rank_bits(step.ranks())?;
			let plans = Plans::lower(&transform, |program| {
				controlled_plan(resources, program, width, padding)
			})?;
			// Every rank admits over one agreed fingerprint.
			let inputs = resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			payload::require_equal(
				step,
				resources,
				&transform,
				&plans,
				Some([&input, &reference]),
			)?;
			let registers =
				AdmittedRegisters::admit(resources, &transform, &input, &reference, padding)?;
			let stages =
				AdmittedStages::admit(resources, &transform, plans, step.ranks(), &inputs, true)?;
			stages.agree_matrix_pairs(step);
			let outer = i32::try_from(width).map_err(|_| crate::Error::Overflow)?;
			step.commit(
				(registers, stages, transform),
				|(registers, stages, transform), effect| {
					let [initial, working, scratch] = registers.materialize()?;
					Ok(PreparedOverlap {
						environment,
						id: effect.sequence(),
						initial,
						working,
						scratch,
						stages: stages.materialize()?,
						outer,
						transform,
					})
				},
			)
		})
	}
}
/// The reference branch's packed amplitudes, and the reservations of the three
/// registers. Nothing here is native.
struct AdmittedRegisters<'env> {
	/// The initial, working and scratch registers.
	storage: [Reservation<'env>; 3],
	amplitudes: Vec<quest_sys::QuestComplex>,
	/// Covers `amplitudes`, and the buffers they were packed from.
	_packing: Reservation<'env>,
	count: QubitCount,
}
impl<'env> AdmittedRegisters<'env> {
	fn admit(
		resources: &'env RuntimeResources,
		transform: &ValidatedTransform,
		input: &[Complex64],
		reference: &[Complex64],
		padding: usize,
	) -> Result<Self> {
		check_vector(input, transform.input().logical_dimension())?;
		check_vector(reference, transform.output().logical_dimension())?;
		let width = transform.operands().num_qubits();
		let count = QubitCount::new(
			width
				.checked_add(1)
				.and_then(|n| n.checked_add(padding))
				.ok_or(crate::Error::Overflow)?,
		)?;
		let dimension = count.dimension();
		let local = super::physical_bit(width)?;
		let coordinate_inputs = transform.input().space().is_coordinate_space()
			&& transform.output().space().is_coordinate_space();
		let packing_bytes = if coordinate_inputs {
			// Only the unpacked and packed state buffers coexist; no isometry.
			bytes_for(dimension, 2)?
		} else {
			bytes_for(
				dimension
					.checked_mul(
						transform
							.input()
							.logical_dimension()
							.checked_add(transform.output().logical_dimension())
							.ok_or(crate::Error::Overflow)?,
					)
					.ok_or(crate::Error::Overflow)?,
				4,
			)?
		};
		let packing = resources.reserve(packing_bytes)?;
		let policy = quest_qsvt::NumericalPolicy {
			max_bytes: packing_bytes,
		};
		let mut amplitudes = reserve_vec(dimension)?;
		amplitudes.resize(dimension, Complex64::new(0.0, 0.0));
		let amplitudes = pack_branch(amplitudes, 0, transform.output(), reference, width, policy)?;
		let amplitudes = pack_branch(amplitudes, local, transform.input(), input, width, policy)?;
		let amplitudes = crate::register::pack(amplitudes.into_iter(), dimension)?;
		let storage = || Register::<StateVector>::admit_allocation(resources, count);
		Ok(Self {
			storage: [storage()?, storage()?, storage()?],
			amplitudes,
			_packing: packing,
			count,
		})
	}
	fn materialize(self) -> Result<[Register<'env, StateVector>; 3]> {
		let [initial, working, scratch] = self.storage;
		let mut initial = Register::allocate_admitted(initial, self.count)?;
		quest_sys::init_arbitrary_pure_state(initial.pin(), &self.amplitudes)
			.context("initializing Hadamard reference")?;
		Ok([
			initial,
			Register::allocate_admitted(working, self.count)?,
			Register::allocate_admitted(scratch, self.count)?,
		])
	}
}
// Scatter exact coordinate embeddings; numerical embeddings retain their admitted
// dense definition. Uses owned-buffer transfer to avoid extra allocation.
fn pack_branch(
	mut amplitudes: Vec<Complex64>,
	offset: usize,
	projection: &quest_qsvt::encoding::Projection,
	coefficients: &[Complex64],
	width: usize,
	policy: quest_qsvt::NumericalPolicy,
) -> Result<Vec<Complex64>> {
	let len = super::physical_bit(width)?;
	let end = offset.checked_add(len).ok_or(crate::Error::Overflow)?;
	let branch = amplitudes
		.get_mut(offset..end)
		.ok_or(crate::Error::Value("overlap preparation branch width"))?;
	let scale = std::f64::consts::FRAC_1_SQRT_2;
	if projection.space().is_coordinate_space() {
		for (logical, &coefficient) in coefficients.iter().enumerate() {
			let physical = projection
				.coordinate_at(logical)?
				.ok_or(crate::Error::Value("overlap preparation coordinate"))?;
			*branch
				.get_mut(physical)
				.ok_or(crate::Error::Value("overlap preparation register width"))? =
				coefficient.mul(scale);
		}
	} else {
		let basis = projection.materialize_isometry(width, policy)?;
		for (row, amplitude) in branch.iter_mut().enumerate() {
			let mut value = Complex64::new(0.0, 0.0);
			for (col, &coefficient) in coefficients.iter().enumerate() {
				value = value.add(basis[(row, col)].mul(coefficient));
			}
			*amplitude = value.mul(scale);
		}
	}
	Ok(amplitudes)
}
fn check_vector(vector: &[Complex64], dimension: usize) -> Result<()> {
	if vector.len() != dimension {
		return Err(crate::Error::Value("logical overlap vector dimension").into());
	}
	let norm = vector
		.iter()
		.fold(0.0_f64, |norm, value| norm.hypot(value.re).hypot(value.im));
	if !norm.is_finite() || norm.sub(1.0).abs() > 1e-12 {
		return Err(crate::Error::Value("overlap vectors must have unit norm within 1e-12").into());
	}
	Ok(())
}
const CONTROLLED_MATRIX_TOLERANCE: f64 = 1e-10;

fn controlled_wires(
	width: usize,
	padding: usize,
) -> quest_compile::Result<(QuantumRegionBuilder, Vec<quest_compile::QubitId>, Control)> {
	let builder = QuantumRegionBuilder::new(
		width
			.checked_add(1)
			.and_then(|n| n.checked_add(padding))
			.ok_or(quest_compile::Error::Budget("Hadamard width"))?,
		0,
	)?;
	let targets = (0..width)
		.map(|q| builder.qubit(q))
		.collect::<quest_compile::Result<Vec<_>>>()?;
	let control = Control::new(builder.qubit(width)?, ControlState::One);
	Ok((builder, targets, control))
}

/// Control the whole coherent stage, leaving high rank wires idle. Only
/// newly wrapped raw matrices acquire the stage's numerical tolerance.
/// This check grants neither a native unitary kernel nor an inverse law.
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "replaces controlled_plan when finite programs store calls"
	)
)]
fn controlled_call(
	resources: &RuntimeResources,
	program: &quest_compile::BoundRegion,
	padding: usize,
) -> crate::Result<quest_compile::language::routine::BoundInvocation> {
	use quest_compile::{Numerical, Routine, language::routine::inspect};
	let stage = Routine::<Numerical>::from_bound(
		program,
		CONTROLLED_MATRIX_TOLERANCE,
		quest_compile::MatrixPolicy {
			max_bytes: resources.memory_budget().bytes(),
		},
		program.limits().compile,
	)
	.map_err(quest_compile::LanguageError::from)?;
	let (builder, targets, control) = controlled_wires(program.num_qubits(), padding)?;
	Ok(inspect::bind(
		&builder.finish()?,
		stage,
		&targets,
		&[control],
		&[],
		&[],
	)?)
}

fn controlled_plan(
	resources: &RuntimeResources,
	program: &quest_compile::BoundRegion,
	width: usize,
	padding: usize,
) -> crate::Result<quest_compile::RegionPlan> {
	let build = || -> quest_compile::Result<_> {
		let fragment = OracleFragment::builder(program.clone())
			.matrix_tolerance(CONTROLLED_MATRIX_TOLERANCE)?
			.matrix_policy(quest_compile::MatrixPolicy {
				max_bytes: resources.memory_budget().bytes(),
			})
			.build()?;
		let (mut builder, targets, control) = controlled_wires(width, padding)?;
		builder.oracle(&fragment, &targets, &[control])?;
		builder.finish()?.bind(&[])?.plan()
	};
	Ok(build()?)
}
/// Three reusable registers and prepared operations.
///
/// Projection of the active
/// branch uses a native scratch state and exact linear recombination; the
/// reference branch survives intermediate postselection. Native weighted-sum
/// calls may allocate small QuEST-internal argument vectors.
pub struct PreparedOverlap<'env, C> {
	environment: &'env C,
	id: Sequence,
	initial: Register<'env, StateVector>,
	working: Register<'env, StateVector>,
	scratch: Register<'env, StateVector>,
	stages: PreparedStages<'env>,
	outer: i32,
	transform: ValidatedTransform,
}
impl<C: ExecutionContext> PreparedOverlap<'_, C> {
	#[must_use]
	pub const fn transform(&self) -> &ValidatedTransform {
		&self.transform
	}
	/// Observe real and imaginary interference from the same transformed state, in one
	/// collective step.
	/// # Errors
	/// A changed numerical configuration rejects the run. After admission, a
	/// single-process failure reports the stage, completed stage count and cause.
	/// The next run restores the working register from the prepared state.
	/// Under MPI a failure after the commit point aborts the job.
	pub fn run(&mut self) -> Result<OverlapObservation> {
		self.environment
			.step(Operation::QsvtRunOverlap, &[self.id], |step| {
				let token = self.stages.admit_run(RegisterShape::of(&self.working))?;
				step.commit(token, |token, _| {
					self.working
						.restore(&self.initial, "restoring Hadamard state")
						.map_err(|source| super::at(super::Stage::InputProjection, 0, source))?;
					self.working.run_admitted(|working| {
						self.stages
							.observe(working, &mut self.scratch, self.outer, &token)
					})
				})
			})
	}
}
impl<'env> PreparedStages<'env> {
	fn observe(
		&mut self,
		working: &mut Register<'env, StateVector>,
		scratch: &mut Register<'env, StateVector>,
		outer: i32,
		token: &NumericalRunToken<'_>,
	) -> Result<OverlapObservation> {
		let mut completed = 0usize;
		conditional_projection(&self.input, working, scratch, outer)
			.map_err(|source| super::at(super::Stage::InputProjection, completed, source))?;
		completed = completed.saturating_add(1);
		self.main
			.run_admitted(working, token)
			.map_err(|source| super::at(super::Stage::Main, completed, source))?;
		completed = completed.saturating_add(1);
		if let Some(bridge) = self.continuation.bridge() {
			conditional_projection(bridge, working, scratch, outer)
				.map_err(|source| super::at(super::Stage::BridgeProjection, completed, source))?;
			completed = completed.saturating_add(1);
		}
		if let Some(continuation) = self.continuation.program_mut() {
			continuation
				.run_admitted(working, token)
				.map_err(|source| super::at(super::Stage::Continuation, completed, source))?;
			completed = completed.saturating_add(1);
		}
		conditional_projection(&self.output, working, scratch, outer)
			.map_err(|source| super::at(super::Stage::OutputProjection, completed, source))?;
		completed = completed.saturating_add(1);
		let readout = (|| -> crate::Result<_> {
			let retained_mass = working.total_probability()?;
			let active_mass = quest_sys::calc_prob_of_qubit_outcome(&working.native, outer, 1)
				.context("reading active Hadamard mass")?;
			scratch.restore(working, "copying Hadamard readout")?;
			quest_sys::apply_hadamard(scratch.pin(), outer).context("real Hadamard readout")?;
			let real_zero = quest_sys::calc_prob_of_qubit_outcome(&scratch.native, outer, 0)
				.context("reading real Hadamard probability")?;
			quest_sys::apply_phase_shift(working.pin(), outer, -std::f64::consts::FRAC_PI_2)
				.context("imaginary Hadamard phase")?;
			quest_sys::apply_hadamard(working.pin(), outer)
				.context("imaginary Hadamard readout")?;
			let imaginary_zero = quest_sys::calc_prob_of_qubit_outcome(&working.native, outer, 0)
				.context("reading imaginary Hadamard probability")?;
			for value in [retained_mass, active_mass, real_zero, imaginary_zero] {
				if !value.is_finite() || value < 0.0 {
					return Err(crate::Error::Value("nonfinite or negative Hadamard mass"));
				}
			}
			Ok(OverlapObservation {
				dispatches: self.dispatches,
				retained_mass,
				active_mass,
				real_zero,
				imaginary_zero,
				overlap: Complex64::new(
					real_zero.mul(2.0).sub(retained_mass),
					imaginary_zero.mul(2.0).sub(retained_mass),
				),
			})
		})();
		readout.map_err(|source| super::at(super::Stage::Readout, completed, source))
	}
}
fn conditional_projection<'env>(
	projection: &PreparedProjection<'_>,
	working: &mut Register<'env, StateVector>,
	scratch: &mut Register<'env, StateVector>,
	outer: i32,
) -> crate::Result<()> {
	scratch.restore(working, "copying conditional projection scratch")?;
	quest_sys::apply_qubit_projector(scratch.pin(), outer, 1)
		.context("selecting active Hadamard branch")?;
	projection.apply(scratch)?;
	quest_sys::apply_qubit_projector(working.pin(), outer, 0)
		.context("preserving reference Hadamard branch")?;
	quest_sys::add_qureg(working.pin(), &scratch.native)
		.context("recombining Hadamard branches")?;
	Ok(())
}
#[derive(Debug, Clone, Copy)]
pub struct OverlapObservation {
	dispatches: NativeDispatchReport,
	retained_mass: f64,
	active_mass: f64,
	real_zero: f64,
	imaginary_zero: f64,
	overlap: Complex64,
}
impl OverlapObservation {
	/// Native API calls in this successful run, per process/rank.
	#[must_use]
	pub const fn native_dispatches(self) -> NativeDispatchReport {
		self.dispatches
	}
	#[must_use]
	pub const fn overlap(self) -> Complex64 {
		self.overlap
	}
	#[must_use]
	pub const fn retained_mass(self) -> f64 {
		self.retained_mass
	}
	#[must_use]
	pub const fn active_mass(self) -> f64 {
		self.active_mass
	}
	#[must_use]
	pub const fn real_zero_mass(self) -> f64 {
		self.real_zero
	}
	#[must_use]
	pub const fn imaginary_zero_mass(self) -> f64 {
		self.imaginary_zero
	}
	#[must_use]
	pub fn transformed_norm(self) -> f64 {
		self.active_mass.mul(2.0).sqrt()
	}
	#[must_use]
	pub fn normalized_overlap(self) -> Option<Complex64> {
		let norm = self.transformed_norm();
		(norm > 0.0).then(|| self.overlap.div(norm))
	}
	#[must_use]
	pub fn real_zero_conditioned(self) -> Option<f64> {
		(self.retained_mass > 0.0).then(|| self.real_zero.div(self.retained_mass))
	}
	#[must_use]
	pub fn imaginary_zero_conditioned(self) -> Option<f64> {
		(self.retained_mass > 0.0).then(|| self.imaginary_zero.div(self.retained_mass))
	}
}

#[cfg(test)]
mod tests;
