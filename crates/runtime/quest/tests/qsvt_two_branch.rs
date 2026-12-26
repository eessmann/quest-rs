//! Full-state tests of standard QSVT against its two-branch definition.
#![cfg(feature = "qsvt")]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "fixed small dense matrices and registers with at most 64 amplitudes"
)]

#[path = "support/prepared_source.rs"]
mod support;

use faer::Mat;
use googletest::prelude::*;
use proptest::{
	prelude::RngExt,
	test_runner::{RngAlgorithm, TestRng},
};
use quest::{
	Complex64 as C, Control, ControlState, Executable, NumericalOperator, OracleFragment, Program,
	QuantumRegionBuilder, QubitCount,
	qsvt::{
		replay_native::ReplayGateExecutor,
		source_transform::{
			Controls, ExecutionLimits, PreparedSource, PreparedSourceTransform, SourceRegister,
			TransformLimits,
		},
	},
};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsp::{PhaseSequence, WxImaginaryU00};
use quest_qsvt::{
	NumericalPolicy,
	encoding::{EncodingBuilder, Left, LogicalSpace, OperandLayout, Right},
	matching::MatchingEncoding,
	replay::{ReplayEncoding, ReplayTransform, TransformSchedule},
	transform::TransformBuilder,
};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, PI};
use support::Amplitudes;

const DEGREES: [usize; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 50, 51];
const ONE: C = C::new(1., 0.);
const ZERO: C = C::new(0., 0.);

#[gtest]
fn dropping_the_projector_sign_would_leave_the_response_on_zero() -> Result<()> {
	support::isolated(
		"dropping_the_projector_sign_would_leave_the_response_on_zero",
		|env| {
			// At degree zero a clean input is inside the right projector. After
			// H, the phases i and -i give i|1> on readout. Losing the sign gives
			// i|0>, even though the total probability remains one.
			let model = support::matching(0, 1.)?;
			let response = 1 << model.num_qubits();
			let policy = NumericalPolicy::default();
			let schedule =
				TransformSchedule::from_parts(model.descriptor()?, vec![FRAC_PI_2], 0., policy)?;
			let transform = ReplayTransform::from_schedule(model, schedule, policy)?;
			let mut prepared =
				env.prepare_matching_transform(&transform, TransformLimits::default())?;
			let mut register = env.state_vector(prepared.num_qubits())?;
			register.init_zero()?;
			prepared.apply(&mut register, false, Controls::NONE)?;
			let i = C::new(0., 1.);
			verify_that!((register.amplitude(response)? - i).norm(), lt(1e-14))?;
			verify_that!((register.amplitude(0)? - i).norm(), gt(0.99))
		},
	)
}

/// H diag(exp(-i r/2) B(+), exp(i r/2) B(-)) H. Each B is a matrix
/// product in the source space. Projector phases are supplied in product
/// order, so the last phase acts first, on the right projector.
fn two_branches(
	source: &Mat<C>,
	left: &Mat<C>,
	right: &Mat<C>,
	phases: &[f64],
	readout: f64,
) -> Mat<C> {
	let n = source.nrows();
	let branch = |sign: f64| {
		let mut product = Mat::identity(n, n);
		for (k, &phase) in phases.iter().rev().enumerate() {
			let projector = if k.is_multiple_of(2) { right } else { left };
			if k != 0 {
				product = if k.is_multiple_of(2) {
					source.adjoint() * &product
				} else {
					source * &product
				};
			}
			// exp(i angle (2P - I)) = exp(-i angle) I + 2i sin(angle) P.
			let angle = sign * phase;
			let rotation = Mat::from_fn(n, n, |i, j| {
				let diagonal = if i == j {
					C::from_polar(1., -angle)
				} else {
					ZERO
				};
				diagonal + C::new(0., 2. * angle.sin()) * projector[(i, j)]
			});
			product = rotation * product;
		}
		product
	};
	let positive = branch(1.);
	let negative = branch(-1.);
	let factor = C::from_polar(0.5, -readout / 2.);
	Mat::from_fn(2 * n, 2 * n, |i, j| {
		let index = (i % n, j % n);
		let a = factor * positive[index];
		let b = factor.conj() * negative[index];
		if i / n == j / n { a + b } else { a - b }
	})
}

#[gtest]
fn matching_transform_agrees_with_both_branches() -> Result<()> {
	support::isolated("matching_transform_agrees_with_both_branches", |env| {
		let count = QubitCount::new(5)?;
		let mut register = env.state_vector(count)?;
		check_matching(env, &mut register, |model| {
			Ok(env.prepare_matching(
				support::shard(model, 0, 1)?,
				count,
				vec![1, 2, 3],
				ExecutionLimits::default(),
			)?)
		})
	})
}

/// The transform occupies the high qubits and the outer control is on bit zero.
/// This places the response in the rank prefix under MPI.
fn compare<R: Amplitudes>(
	register: &mut R,
	route: &str,
	degree: usize,
	expected: &Mat<C>,
	mut run: impl FnMut(&mut R, bool, Controls) -> Result<()>,
) -> Result<()> {
	let input = support::state(QubitCount::new(5)?);
	let n = expected.nrows();
	let stride = input.len() / n;
	for controls in [Controls::NONE, Controls::new(1, 0)?, Controls::new(1, 1)?] {
		for adjoint in [false, true] {
			register.load(&input)?;
			run(register, adjoint, controls)?;
			let output = register.read()?;
			verify_that!(output.len(), eq(register.range().len()))?;
			for (index, z) in register.range().zip(output) {
				let row = index / stride;
				let start = index % stride;
				let target = if index & controls.mask() == controls.value() {
					(0..n)
						.map(|j| {
							let entry = if adjoint {
								expected[(j, row)].conj()
							} else {
								expected[(row, j)]
							};
							entry * input[start + stride * j]
						})
						.sum::<C>()
				} else {
					input[index]
				};
				// Keep peers in step if a rank finds a bad amplitude.
				verify_that!((z - target).norm(), le(2e-12)).and_log_failure_with_message(|| {
					format!(
						"{route}, degree {degree}, {controls:?}, adjoint={adjoint}, basis {index}, got {z}, expected {target}"
					)
				});
			}
		}
	}
	Ok(())
}

/// One colour, three rows and four columns. Columns 0, 1 and 3 advance
/// cyclically, so the completion maps 2 to 3. The unit entry fixes beta.
fn matching_matrix(a: C, b: C) -> Mat<C> {
	let mut matrix = Mat::zeros(8, 8);
	for (col, z) in [a, b, ZERO, ONE].into_iter().enumerate() {
		let row = (col + 1) % 4;
		let cosine = z.norm();
		let sine = (1. - z.norm_sqr()).sqrt();
		let phase = if col == 2 { ONE } else { z / cosine };
		matrix[(2 * row, 2 * col)] = z;
		matrix[(2 * row + 1, 2 * col)] = C::new(sine, 0.);
		matrix[(2 * row, 2 * col + 1)] = -phase * sine;
		matrix[(2 * row + 1, 2 * col + 1)] = C::new(cosine, 0.);
	}
	matrix
}

fn check_matching<'env, S>(
	env: &'env S::Context,
	register: &mut SourceRegister<'env, 'env, S>,
	prepare: impl Fn(&MatchingEncoding) -> Result<S>,
) -> Result<()>
where
	S: PreparedSource<'env>,
	SourceRegister<'env, 'env, S>: Amplitudes,
{
	let policy = NumericalPolicy::default();
	let mut executor = ReplayGateExecutor::new(env, QubitCount::new(5)?)?;
	let mut rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
	let projector = |size| {
		Mat::from_fn(8, 8, |i, j| {
			if i == j && i % 2 == 0 && i / 2 < size {
				ONE
			} else {
				ZERO
			}
		})
	};
	for degree in DEGREES {
		let mut entry = || C::from_polar(rng.random_range(0.1..0.9), rng.random_range(-3.0..3.0));
		let (a, b) = (entry(), entry());
		let phases: Vec<_> = (0..=degree).map(|_| rng.random_range(-2.0..2.0)).collect();
		let readout = rng.random_range(-2.0..2.0);
		let expected = two_branches(
			&matching_matrix(a, b),
			&projector(3),
			&projector(4),
			&phases,
			readout,
		);
		let matrix = SparseMatrix::from_triplets(
			3,
			4,
			SparseFormat::Csr,
			vec![(1, 0, a), (2, 1, b), (0, 3, ONE)],
			SparseLimits::default(),
		)?;
		let model = MatchingEncoding::from_sparse(&matrix, policy)?;
		let schedule = TransformSchedule::from_parts(model.descriptor()?, phases, readout, policy)?;
		let mut transform = PreparedSourceTransform::prepare(
			prepare(&model)?,
			4,
			schedule.clone(),
			TransformLimits::default(),
		)?;
		let replay = ReplayTransform::from_schedule(model, schedule, policy)?;
		compare(
			register,
			"gate stream",
			degree,
			&expected,
			|register, adjoint, controls| {
				executor.replay(register, |visitor| {
					replay.visit_mapped_gates(
						&[1, 2, 3, 4],
						controls.mask(),
						controls.value(),
						adjoint,
						visitor,
					)
				})?;
				Ok(())
			},
		)?;
		compare(
			register,
			"native matching",
			degree,
			&expected,
			|register, adjoint, controls| {
				transform.apply(register, adjoint, controls)?;
				Ok(())
			},
		)?;
	}
	Ok(())
}

#[cfg(all(feature = "mpi", quest_native_mpi))]
#[gtest]
fn matching_transform_agrees_across_ranks() -> Result<()> {
	support::on_ranks("matching_transform_agrees_across_ranks", &[2, 4], |comm| {
		let env = quest::collective::CollectiveEnvironment::builder(comm).build()?;
		let count = QubitCount::new(5)?;
		let mut register = env.state_vector_local(count)?;
		check_matching(&env, &mut register, |model| {
			Ok(env.prepare_matching(
				support::shard(
					model,
					usize::try_from(comm.rank())?,
					usize::try_from(comm.size())?,
				)?,
				count,
				vec![1, 2, 3],
				ExecutionLimits::default(),
			)?)
		})
	})
}

#[gtest]
fn dense_transform_agrees_with_both_branches() -> Result<()> {
	support::isolated("dense_transform_agrees_with_both_branches", |env| {
		let mut register = env.state_vector(QubitCount::new(5)?)?;
		check_dense(&mut register, |r, program| {
			env.prepare(program)?.run(r, &quest::RunInputs::default())?;
			Ok(())
		})
	})
}

fn dense_program(
	body: &OracleFragment,
	adjoint: bool,
	controls: Controls,
) -> Result<Program<Executable>> {
	let mut builder = QuantumRegionBuilder::new(5, 0)?;
	let targets = [builder.qubit(3)?, builder.qubit(4)?];
	let control = if controls == Controls::NONE {
		None
	} else {
		let state = if controls.value() == 0 {
			ControlState::Zero
		} else {
			ControlState::One
		};
		Some(Control::new(builder.qubit(0)?, state))
	};
	let body = if adjoint {
		body.adjoint()
	} else {
		body.clone()
	};
	builder.oracle(&body, &targets, control.as_slice())?;
	Ok(Program::from_bound_region(builder.finish()?.bind(&[])?)?.compile()?)
}

/// A one-qubit numerical source, with either a coordinate or a genuinely
/// complex output projector. Bits 1 and 2 are idle to fit dense operations at four ranks.
fn check_dense<R: Amplitudes>(
	register: &mut R,
	mut run: impl FnMut(&mut R, Program<Executable>) -> Result<()>,
) -> Result<()> {
	let p = NumericalPolicy::default();
	let mut rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
	let right = faer::mat![[ONE, ZERO], [ZERO, ZERO]];
	let basis = faer::mat![[C::new(FRAC_1_SQRT_2, 0.)], [C::new(0., FRAC_1_SQRT_2)]];
	let cases = [
		(
			LogicalSpace::<Left>::coordinates(2, &[1], p)?,
			faer::mat![[ZERO, ZERO], [ZERO, ONE]],
		),
		(
			LogicalSpace::from_isometry(basis.as_ref(), p)?,
			&basis * basis.adjoint(),
		),
	];
	for (left, projector) in cases {
		for degree in DEGREES {
			let (sin, cos) = rng.random_range(0.1_f64..1.5).sin_cos();
			let a = C::from_polar(sin, rng.random_range(-PI..PI));
			let b = C::from_polar(cos, rng.random_range(-PI..PI));
			let source = faer::mat![[a, -b.conj()], [b, a.conj()]];
			let phases: Vec<_> = (0..=degree).map(|_| rng.random_range(-2.0..2.0)).collect();
			let readout = -PI * f64::from(u32::try_from(degree.saturating_sub(1))?);
			let expected = two_branches(&source, &projector, &right, &phases, readout);

			let mut body = QuantumRegionBuilder::new(1, 0)?;
			body.numerical(
				NumericalOperator::from_view(source.as_ref(), p.matrix_policy())?,
				&[body.qubit(0)?],
				&[],
			)?;
			let oracle = OracleFragment::builder(body.finish()?.bind(&[])?)
				.matrix_tolerance(1e-12)?
				.build()?;
			let encoding = EncodingBuilder::new()
				.oracle(oracle)
				.left(left.clone())
				.right(LogicalSpace::<Right>::coordinates(2, &[0], p)?)
				.normalization(1.)?
				.build()?;
			// Invert the Wx convention at the input, keeping the independent
			// product in terms of the original projector phases.
			let wx = phases
				.iter()
				.enumerate()
				.map(|(j, phi)| {
					phi + if degree != 0 && (j == 0 || j == degree) {
						FRAC_PI_4
					} else {
						FRAC_PI_2
					}
				})
				.collect();
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.operands(OperandLayout::new(2, vec![0], 1, None)?)
				.standard(PhaseSequence::<WxImaginaryU00>::builder(wx).build()?)
				.build()?;
			let body = OracleFragment::builder(transform.main().clone())
				.matrix_tolerance(1e-12)?
				.build()?;
			compare(
				register,
				"standard dense",
				degree,
				&expected,
				|r, adjoint, controls| run(r, dense_program(&body, adjoint, controls)?),
			)?;
		}
	}
	Ok(())
}

#[cfg(all(feature = "mpi", quest_native_mpi))]
#[gtest]
fn dense_transform_agrees_across_ranks() -> Result<()> {
	support::on_ranks("dense_transform_agrees_across_ranks", &[2, 4], |comm| {
		let env = quest::collective::CollectiveEnvironment::builder(comm).build()?;
		let mut register = env.state_vector_local(QubitCount::new(5)?)?;
		check_dense(&mut register, |r, program| {
			env.prepare_coherent(program)?.run(r)?;
			Ok(())
		})
	})
}
