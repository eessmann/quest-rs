//! The QSVT composites over MPI: only what distribution adds to `qsvt_runtime`.
#![cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "fixtures of at most 32 amplitudes"
)]
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::collective::{CollectiveEnvironment, RejectionCause};
use quest::qsvt::Error;
use quest::{Complex64, MemoryBudget, QubitCount};
use quest_compile::{Gate, OracleFragment, QuantumRegionBuilder};
use quest_qsp::{ControlSequence, PhaseSequence, WxSymmetric};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::encoding::{
	DenseEncodingBuilder, EncodingBuilder, Left, LogicalSpace, OperandLayout, ProjectedEncoding,
	Right,
};
use quest_qsvt::transform::{GramArgument, RouteResponse, TransformBuilder, ValidatedTransform};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};
use support::Amplitudes;

const ONE: Complex64 = Complex64::new(1., 0.);
const ZERO: Complex64 = Complex64::new(0., 0.);

fn phases() -> Result<PhaseSequence<WxSymmetric>> {
	Ok(PhaseSequence::builder(vec![0.2, 0.2]).build()?)
}
/// The response qubit controls the source, so two ranks need an idle qubit to hold both.
fn standard(encoding: ProjectedEncoding) -> Result<ValidatedTransform> {
	Ok(TransformBuilder::new()
		.encoding(encoding)
		.operands(OperandLayout::canonical(1, false)?.with_idle_high_qubits(1)?)
		.standard(phases()?)
		.build()?)
}
/// A transform of the matrix `[value]`.
fn scalar(value: Complex64) -> Result<ValidatedTransform> {
	let matrix = faer::Mat::from_fn(1, 1, |_, _| value);
	standard(
		DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
			.normalization(1.0)?
			.build()?,
	)
}
/// [`scalar`], with another output space on its one source qubit.
fn onto(left: LogicalSpace<Left>) -> Result<ValidatedTransform> {
	let oracle = scalar(Complex64::new(0.3, 0.4))?
		.encoding()
		.oracle()
		.clone();
	let right = LogicalSpace::<Right>::coordinates(2, &[0], NumericalPolicy::default())?;
	standard(
		EncodingBuilder::new()
			.oracle(oracle)
			.left(left)
			.right(right)
			.normalization(1.)?
			.build()?,
	)
}
/// `column` as a dense isometry.
fn isometry(column: &[Complex64]) -> Result<LogicalSpace<Left>> {
	let basis = faer::Mat::from_fn(column.len(), 1, |row, _| column[row]);
	Ok(LogicalSpace::from_isometry(
		basis.as_ref(),
		NumericalPolicy::default(),
	)?)
}
fn differs(error: &Error) -> bool {
	matches!(
		error,
		Error::Runtime(quest::Error::Rejected(rejection))
			if rejection.cause() == RejectionCause::CommonInputsDiffer
	)
}

#[gtest]
fn an_unequal_transform_vector_or_budget_is_rejected_on_every_rank() -> Result<()> {
	support::on_ranks(
		"an_unequal_transform_vector_or_budget_is_rejected_on_every_rank",
		&[2],
		|comm| {
			let first = comm.rank() == 0;
			// Enough for every small transform here, but not for the grown overlap.
			let budget = if first { 256 << 10 } else { 64 << 20 };
			let environment = CollectiveEnvironment::builder(comm)
				.memory_budget(MemoryBudget::new(budget))
				.build()?;
			let baseline = environment.view().allocated_bytes();
			let released = || verify_that!(environment.view().allocated_bytes(), eq(baseline));

			let policy = NumericalPolicy::default();
			let imaginary = if first { 0.4 } else { -0.4 };
			let origin = usize::from(!first);
			for (difference, transform) in [
				("block", scalar(Complex64::new(0.3, imaginary))?),
				// The same projector, held in different native storage.
				(
					"representation",
					onto(if first {
						LogicalSpace::coordinates(2, &[0], policy)?
					} else {
						isometry(&[ONE, ZERO])?
					})?,
				),
				(
					"range",
					onto(LogicalSpace::logical_range(2, origin..origin + 1, policy)?)?,
				),
			] {
				let error = environment.qsvt().transform(transform).prepare().err();
				verify_that!(error.as_ref().is_some_and(differs), eq(true))
					.with_failure_message(|| format!("unequal {difference}: {error:?}"))?;
				released()?;
			}

			let sign = if first { ONE } else { -ONE };
			for (input, reference) in [(sign, ONE), (ONE, sign)] {
				let error = environment
					.qsvt()
					.transform(scalar(Complex64::new(0.3, 0.4))?)
					.overlap()
					.input(vec![input])
					.reference(vec![reference])
					.prepare()
					.err();
				verify_that!(error.as_ref().is_some_and(differs), eq(true)).with_failure_message(
					|| format!("input {input}, reference {reference}: {error:?}"),
				)?;
				released()?;
			}

			// Idle width leaves the circuits small, but not the overlap's registers.
			let small = scalar(Complex64::new(0.3, 0.4))?;
			let grown = TransformBuilder::new()
				.encoding(small.encoding().clone())
				.operands(small.operands().clone().with_idle_high_qubits(8)?)
				.standard(phases()?)
				.build()?;
			let error = environment
				.qsvt()
				.transform(grown)
				.overlap()
				.input(vec![ONE])
				.reference(vec![ONE])
				.prepare()
				.err();
			let expected = match &error {
				Some(Error::Runtime(quest::Error::Budget { .. })) => first,
				Some(Error::Runtime(quest::Error::Rejected(rejection))) => {
					!first && rejection.cause() == RejectionCause::AnotherRank
				}
				_ => false,
			};
			verify_that!(expected, eq(true)).with_failure_message(|| format!("{error:?}"))?;
			released()
		},
	)
}

/// The rank prefix holds the source's lowest qubit, and at four ranks an idle one too.
#[gtest]
fn a_transform_and_an_overlap_cross_the_partitions() -> Result<()> {
	support::on_ranks(
		"a_transform_and_an_overlap_cross_the_partitions",
		&[2, 4],
		|comm| {
			let policy = NumericalPolicy::default();
			// The controlled source fills the local partition at either size.
			let idle = usize::from(comm.size() == 4);
			let width = 5 + idle;
			let entries = [
				[(0.05, 0.), (0.1, -0.03), (0.15, -0.06)],
				[(0.1, 0.03), (0.15, 0.), (0.2, -0.03)],
			];
			let matrix = faer::Mat::from_fn(2, 3, |row, col| {
				let (re, im) = entries[row][col];
				Complex64::new(re, im)
			});
			let transform = TransformBuilder::new()
				.encoding(
					DenseEncodingBuilder::new(matrix.as_ref(), policy)?
						.normalization(1.0)?
						.build()?,
				)
				.operands(
					OperandLayout::new(5, vec![4, 1, 3], 2, Some(0))?
						.with_idle_high_qubits(idle)?,
				)
				.multiplication_odd(RouteResponse::<GramArgument>::imported(
					ControlSequence::builder()
						.angles(&[0.21, -0.34], &[0.37, -0.28])?
						.build()?,
				))
				.build()?;
			verify_that!(transform.bridge().is_some(), eq(true))?;

			let input = [
				Complex64::new(0.6, 0.),
				Complex64::new(0., 0.48),
				Complex64::new(-0.64, 0.),
			];
			let reference = [Complex64::new(0.6, 0.), Complex64::new(0., 0.8)];
			let block = transform.materialize_block()?;
			let output: Vec<Complex64> = (0..2)
				.map(|row| (0..3).map(|col| block[(row, col)] * input[col]).sum())
				.collect();
			let mass: f64 = output.iter().map(Complex64::norm_sqr).sum();
			let embed = |basis: faer::Mat<Complex64>, vector: &[Complex64]| -> Vec<Complex64> {
				(0..basis.nrows())
					.map(|row| {
						vector
							.iter()
							.enumerate()
							.map(|(col, &value)| basis[(row, col)] * value)
							.sum()
					})
					.collect()
			};

			let environment = CollectiveEnvironment::builder(comm).build()?;
			let mut register = environment.state_vector_local(QubitCount::new(width)?)?;
			register.load(&embed(
				transform.input().materialize_isometry(width, policy)?,
				&input,
			))?;
			let mut expected = embed(
				transform.output().materialize_isometry(width, policy)?,
				&output,
			);
			let mut prepared = environment.qsvt().transform(transform.clone()).prepare()?;
			let result = prepared.run(&mut register)?;
			verify_that!(result.mass().retained(), near(mass, 2e-12))?;
			let register = result.release();
			verify_that!(register.holds(&expected, 2e-12)?, eq(true))?;

			register.load(&embed(
				transform.input().materialize_isometry(width, policy)?,
				&input,
			))?;
			let conditioned = prepared.run(register)?.condition()?;
			for amplitude in &mut expected {
				*amplitude /= mass.sqrt();
			}
			verify_that!(conditioned.register().holds(&expected, 2e-12)?, eq(true))?;

			let observed = environment
				.qsvt()
				.transform(transform)
				.overlap()
				.input(input.to_vec())
				.reference(reference.to_vec())
				.prepare()?
				.run()?;
			let overlap: Complex64 = reference
				.iter()
				.zip(&output)
				.map(|(reference, output)| reference.conj() * output)
				.sum();
			verify_that!((observed.overlap() - overlap).norm(), lt(2e-12))?;
			verify_that!(observed.active_mass(), near(mass / 2., 2e-12))
		},
	)
}

/// An identity source leaves only the Hadamards on the response qubit dense.
#[gtest]
fn a_dense_gate_over_the_local_partition_is_rejected_on_every_rank() -> Result<()> {
	support::on_ranks(
		"a_dense_gate_over_the_local_partition_is_rejected_on_every_rank",
		&[4],
		|comm| {
			let policy = NumericalPolicy::default();
			let transform = |idle| -> Result<ValidatedTransform> {
				let oracle =
					OracleFragment::builder(QuantumRegionBuilder::new(1, 0)?.finish()?.bind(&[])?)
						.matrix_tolerance(1e-12)?
						.build()?;
				let encoding = EncodingBuilder::new()
					.oracle(oracle)
					.left(LogicalSpace::<Left>::coordinates(2, &[0], policy)?)
					.right(LogicalSpace::<Right>::coordinates(2, &[0], policy)?)
					.normalization(1.)?
					.build()?;
				Ok(TransformBuilder::new()
					.encoding(encoding)
					.operands(OperandLayout::canonical(1, false)?.with_idle_high_qubits(idle)?)
					.standard(phases()?)
					.build()?)
			};
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let baseline = environment.view().allocated_bytes();
			let error = environment.qsvt().transform(transform(0)?).prepare().err();
			verify_that!(
				matches!(
					error,
					Some(Error::Runtime(quest::Error::Unsupported(
						"distributed communication buffer cannot hold the gate's mixed amplitudes"
					)))
				),
				eq(true)
			)?;
			verify_that!(environment.view().allocated_bytes(), eq(baseline))?;
			let mut register = environment.state_vector_local(QubitCount::new(3)?)?;
			register.init_zero()?;
			let mut prepared = environment.qsvt().transform(transform(1)?).prepare()?;
			let mass = prepared.run(&mut register)?.mass();
			verify_that!(mass.input(), near(1., 1e-12))
		},
	)
}

/// Every gate fits one local qubit, but the output projection is dense over two. The
/// overlap's idle qubits make room for the same projection.
#[gtest]
fn a_dense_projection_over_the_local_partition_is_rejected_on_every_rank() -> Result<()> {
	support::on_ranks(
		"a_dense_projection_over_the_local_partition_is_rejected_on_every_rank",
		&[8],
		|comm| {
			let mut source = QuantumRegionBuilder::new(2, 0)?;
			for qubit in [source.qubit(0)?, source.qubit(1)?] {
				source.gate(Gate::H, &[qubit], &[])?;
			}
			let encoding = EncodingBuilder::new()
				.oracle(
					OracleFragment::builder(source.finish()?.bind(&[])?)
						.matrix_tolerance(1e-12)?
						.build()?,
				)
				.left(isometry(&[
					Complex64::new(FRAC_1_SQRT_2, 0.),
					ZERO,
					ZERO,
					Complex64::new(0., FRAC_1_SQRT_2),
				])?)
				.right(LogicalSpace::<Right>::coordinates(
					4,
					&[0],
					NumericalPolicy::default(),
				)?)
				.normalization(1.)?
				.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.multiplication_odd(RouteResponse::<GramArgument>::imported(
					ControlSequence::builder()
						.angles(&[FRAC_PI_2], &[0.])?
						.build()?,
				))
				.build()?;
			let expected = transform.materialize_block()?[(0, 0)];
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let baseline = environment.view().allocated_bytes();
			let error = environment
				.qsvt()
				.transform(transform.clone())
				.prepare()
				.err();
			verify_that!(
				matches!(
					error,
					Some(Error::Runtime(quest::Error::Value(message)))
						if message.starts_with("dense QSVT projection exceeds")
				),
				eq(true)
			)
			.with_failure_message(|| format!("{error:?}"))?;
			verify_that!(environment.view().allocated_bytes(), eq(baseline))?;
			let observed = environment
				.qsvt()
				.transform(transform)
				.overlap()
				.input(vec![ONE])
				.reference(vec![ONE])
				.prepare()?
				.run()?;
			verify_that!((observed.overlap() - expected).norm(), lt(2e-12))
		},
	)
}

#[gtest]
fn subgroups_run_independent_transforms() -> Result<()> {
	support::on_ranks("subgroups_run_independent_transforms", &[4], |world| {
		let color = world.rank() / 2;
		let subgroup = world.split(Some(color), world.rank())?.or_fail()?;
		let environment = CollectiveEnvironment::builder(&subgroup).build()?;
		let transform = scalar(Complex64::new(if color == 0 { 0.3 } else { 0.6 }, 0.2))?;
		let expected = transform.materialize_block()?[(0, 0)];
		let mut overlap = environment
			.qsvt()
			.transform(transform)
			.overlap()
			.input(vec![ONE])
			.reference(vec![ONE])
			.prepare()?;
		// The groups make different numbers of calls.
		for _ in 0..=color {
			let observed = overlap.run()?.overlap();
			verify_that!((observed - expected).norm(), lt(2e-12))?;
		}
		Ok(())
	})
}
