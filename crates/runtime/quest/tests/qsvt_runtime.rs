#![cfg(feature = "qsvt")]
#[path = "support/prepared_source.rs"]
mod support;
use googletest::prelude::*;
use quest::qsvt::{Error, Stage};
use quest::{Complex64, Environment, QubitCount};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::encoding::DenseEncodingBuilder;
use quest_qsvt::transform::TransformBuilder;
use std::ops::Mul;

fn isolated(name: &str, body: impl FnOnce() -> googletest::Result<()>) -> googletest::Result<()> {
	if std::env::var("QUEST_QSVT_TEST").as_deref() == Ok(name) {
		return body();
	}
	let status = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env("QUEST_QSVT_TEST", name)
		.status()?;
	expect_true!(status.success());
	Ok(())
}
#[gtest]
fn prepared_transform_preserves_phase_mass_and_reuses_resources() -> googletest::Result<()> {
	isolated(
		"prepared_transform_preserves_phase_mass_and_reuses_resources",
		|| {
			let snapshot = {
				let environment = Environment::builder().build()?;
				let matrix = faer::Mat::from_fn(1, 1, |_, _| Complex64::new(0.3, 0.4));
				let encoding =
					DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
						.normalization(1.0)?
						.build()?;
				let phases =
					PhaseSequence::<WxSymmetric>::builder(vec![std::f64::consts::FRAC_PI_4; 2])
						.build()?;
				let transform = TransformBuilder::new()
					.encoding(encoding)
					.standard(phases)
					.build()?;
				let reference = transform.materialize_block()?;
				let width = transform.operands().num_qubits();
				let baseline = environment.allocated_bytes();
				{
					let _prepared = environment.qsvt().transform(transform.clone()).prepare()?;
					expect_gt!(environment.allocated_bytes(), baseline);
				}
				expect_eq!(environment.allocated_bytes(), baseline);
				let mut prepared = environment.qsvt().transform(transform).prepare()?;
				let mut register = environment.state_vector(QubitCount::new(width)?)?;
				let bytes = environment.allocated_bytes();
				for _ in 0..3 {
					register.init_zero()?;
					let result = prepared.run(&mut register)?;
					expect_that!(
						result.mass().retained(),
						near(reference[(0, 0)].norm_sqr(), 1e-12)
					);
					let actual = result.logical_snapshot()?;
					expect_that!(actual[(0, 0)].re, near(reference[(0, 0)].re, 1e-12));
					expect_that!(actual[(0, 0)].im, near(reference[(0, 0)].im, 1e-12));
					let _ = result.release();
					expect_eq!(environment.allocated_bytes(), bytes);
				}
				register.init_zero()?;
				let result = prepared.run(&mut register)?.condition()?;
				expect_that!(result.register().total_probability()?, near(1.0, 1e-12));
				result.logical_snapshot()?
			};
			expect_false!(quest_sys::is_quest_env_init());
			expect_that!(snapshot[(0, 0)].norm_sqr(), near(1.0, 1e-12));
			Ok(())
		},
	)
}

#[gtest]
fn an_invalid_initial_mass_fails_input_projection_and_requires_recovery() -> googletest::Result<()>
{
	support::isolated(
		"an_invalid_initial_mass_fails_input_projection_and_requires_recovery",
		|environment| {
			let matrix = faer::Mat::from_fn(1, 1, |_, _| Complex64::new(0.3, 0.4));
			let encoding = DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
				.normalization(1.0)?
				.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.standard(PhaseSequence::<WxSymmetric>::builder(vec![0.2, 0.2]).build()?)
				.build()?;
			let mut prepared = environment.qsvt().transform(transform).prepare()?;
			let mut register = environment.state_vector(QubitCount::new(2)?)?;
			let mut narrow = environment.state_vector(QubitCount::new(1)?)?;
			let amplitudes = [Complex64::new(0.5, -0.5), Complex64::new(-0.5, 0.5)];
			narrow.init_pure(&amplitudes)?;
			expect_true!(matches!(
				prepared.run(&mut narrow),
				Err(Error::Runtime(quest::Error::RegisterMismatch))
			));
			expect_eq!(narrow.amplitudes(0, 2)?, amplitudes);

			register.init_pure(&[Complex64::new(f64::MAX, 0.); 4])?;
			expect_true!(matches!(
				prepared.run(&mut register),
				Err(Error::Execution {
					stage: Stage::InputProjection,
					completed_stages: 0,
					source: quest::Error::Value("nonfinite or negative squared norm"),
				})
			));
			expect_true!(matches!(
				register.snapshot(),
				Err(quest::Error::IndeterminateRegister)
			));
			expect_true!(matches!(
				prepared.run(&mut register),
				Err(Error::Runtime(quest::Error::IndeterminateRegister))
			));
			register.init_zero()?;
			expect_eq!(prepared.run(&mut register)?.mass().initial(), 1.);
			Ok(())
		},
	)
}

#[gtest]
fn an_invalid_output_mass_reports_two_completed_stages() -> googletest::Result<()> {
	support::isolated(
		"an_invalid_output_mass_reports_two_completed_stages",
		|environment| {
			use quest_qsvt::encoding::{EncodingBuilder, LogicalSpace};
			let policy = NumericalPolicy::default();
			let one = Complex64::new(1., 0.);
			let zero = Complex64::new(0., 0.);
			let matrix = faer::mat![[one]];
			let source = DenseEncodingBuilder::new(matrix.as_ref(), policy)?
				.normalization(1.)?
				.build()?;
			// The output basis is within the 1e-12 isometry tolerance. Its
			// projector slightly enlarges the state, overflowing only the
			// final squared norm of this degree-one identity transform.
			let basis = faer::mat![[Complex64::new(1.000_000_000_000_3, 0.)], [zero]];
			let encoding = EncodingBuilder::new()
				.oracle(source.oracle().clone())
				.right(source.right().clone())
				.left(LogicalSpace::from_isometry(basis.as_ref(), policy)?)
				.normalization(1.)?
				.build()?;
			let phases =
				PhaseSequence::<WxSymmetric>::builder(vec![std::f64::consts::FRAC_PI_4; 2])
					.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.standard(phases)
				.build()?;
			let mut prepared = environment.qsvt().transform(transform).prepare()?;
			let mut register = environment.state_vector(QubitCount::new(2)?)?;
			let amplitude = Complex64::new(f64::MAX.sqrt().mul(0.999_999_999_999_9), 0.);
			register.init_pure(&[amplitude, zero, zero, zero])?;
			expect_true!(register.total_probability()?.is_finite());
			let error = prepared.run(&mut register).err().or_fail()?;
			verify_that!(
				error,
				matches_pattern!(Error::Execution {
					stage: eq(&Stage::OutputProjection),
					completed_stages: eq(&2),
					source: matches_pattern!(quest::Error::Value(_)),
				})
			)?;
			expect_true!(matches!(
				register.snapshot(),
				Err(quest::Error::IndeterminateRegister)
			));
			Ok(())
		},
	)
}

/// Each call is one collective step, so every rank of a distributed run takes the same
/// number of steps. The probe between two calls consumes one number itself.
#[gtest]
#[allow(
	clippy::arithmetic_side_effects,
	reason = "offsets of small sequence numbers"
)]
fn preparing_running_and_conditioning_are_one_step_each() -> googletest::Result<()> {
	support::isolated(
		"preparing_running_and_conditioning_are_one_step_each",
		|environment| {
			let matrix = faer::Mat::from_fn(1, 1, |_, _| Complex64::new(0.3, 0.4));
			let encoding = DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
				.normalization(1.0)?
				.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.standard(PhaseSequence::<WxSymmetric>::builder(vec![0.2, 0.2]).build()?)
				.build()?;
			let mut register =
				environment.state_vector(QubitCount::new(transform.operands().num_qubits())?)?;
			let start = support::next_sequence(environment)?;
			let mut prepared = environment.qsvt().transform(transform.clone()).prepare()?;
			expect_that!(support::next_sequence(environment)?, eq(start + 2));
			let result = prepared.run(&mut register)?;
			expect_that!(support::next_sequence(environment)?, eq(start + 4));
			let _ = result.condition()?.release();
			expect_that!(support::next_sequence(environment)?, eq(start + 6));
			let mut overlap = environment
				.qsvt()
				.transform(transform)
				.overlap()
				.input(vec![Complex64::new(1.0, 0.0)])
				.reference(vec![Complex64::new(1.0, 0.0)])
				.prepare()?;
			expect_that!(support::next_sequence(environment)?, eq(start + 8));
			overlap.run()?;
			expect_that!(support::next_sequence(environment)?, eq(start + 10));
			Ok(())
		},
	)
}

#[gtest]
fn rectangular_generalized_routes_match_full_subnormalized_references() -> googletest::Result<()> {
	isolated(
		"rectangular_generalized_routes_match_full_subnormalized_references",
		|| {
			use quest_qsp::ControlSequence;
			use quest_qsvt::encoding::OperandLayout;
			let environment = Environment::builder().build()?;
			let matrix = faer::Mat::from_fn(2, 3, |r, c| {
				Complex64::new(
					0.05 * f64::from(u32::try_from(r.saturating_add(c).saturating_add(1)).unwrap()),
					0.03 * f64::from(
						i32::try_from(r)
							.unwrap()
							.saturating_sub(i32::try_from(c).unwrap()),
					),
				)
			});
			let encoding = DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
				.normalization(1.0)?
				.build()?;
			let controls = ControlSequence::builder()
				.angles(&[0.21, -0.34], &[0.37, -0.28])?
				.build()?;
			let build = || {
				TransformBuilder::new()
					.encoding(encoding.clone())
					.operands(OperandLayout::new(5, vec![4, 1, 3], 2, Some(0)).unwrap())
			};
			let transforms = [
				build()
					.hermitianized_full(quest_qsvt::transform::RouteResponse::<
						quest_qsvt::transform::HermitianArgument,
					>::imported(controls.clone()))
					.build()?,
				build()
					.hermitianized_even(
						quest_qsvt::transform::RouteResponse::<
							quest_qsvt::transform::HermitianArgument,
						>::imported(controls.clone())
						.even_component(),
					)
					.build()?,
				build()
					.hermitianized_odd(
						quest_qsvt::transform::RouteResponse::<
							quest_qsvt::transform::HermitianArgument,
						>::imported(controls.clone())
						.odd_component(),
					)
					.build()?,
				build()
					.multiplication_even(quest_qsvt::transform::RouteResponse::<
						quest_qsvt::transform::GramArgument,
					>::imported(controls.clone()))
					.build()?,
				build()
					.multiplication_odd(quest_qsvt::transform::RouteResponse::<
						quest_qsvt::transform::GramArgument,
					>::imported(controls))
					.build()?,
			];
			for transform in transforms {
				let expected = transform.materialize_block()?;
				let basis = transform
					.input()
					.materialize_isometry(5, NumericalPolicy::default())?;
				let amplitudes: Vec<_> = (0..basis.nrows()).map(|r| basis[(r, 0)]).collect();
				let mut prepared = environment.qsvt().transform(transform).prepare()?;
				let mut register = environment.state_vector(QubitCount::new(5)?)?;
				register.init_pure(&amplitudes)?;
				let before = environment.allocated_bytes();
				let result = prepared.run(&mut register)?;
				let actual = result.logical_snapshot()?;
				let mass: f64 = (0..expected.nrows())
					.map(|r| expected[(r, 0)].norm_sqr())
					.sum();
				expect_that!(result.mass().retained(), near(mass, 2e-12));
				for r in 0..expected.nrows() {
					expect_that!(actual[(r, 0)].re, near(expected[(r, 0)].re, 2e-12));
					expect_that!(actual[(r, 0)].im, near(expected[(r, 0)].im, 2e-12));
				}
				let _ = result.release();
				expect_eq!(environment.allocated_bytes(), before);
			}
			Ok(())
		},
	)
}

#[gtest]
fn conditioning_distinguishes_zero_success_from_a_native_failure() -> googletest::Result<()> {
	isolated(
		"conditioning_distinguishes_zero_success_from_a_native_failure",
		|| {
			let environment = Environment::builder().build()?;
			let matrix = faer::Mat::from_fn(1, 1, |_, _| Complex64::new(0.3, 0.4));
			let encoding = DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
				.normalization(1.0)?
				.build()?;
			let phases = PhaseSequence::<WxSymmetric>::builder(vec![0.2, 0.2]).build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.standard(phases)
				.build()?;
			let mut prepared = environment.qsvt().transform(transform).prepare()?;
			let mut register = environment.state_vector(QubitCount::new(2)?)?;
			register.x(0)?; // Exact input projection annihilation, not a rounded zero polynomial.
			let result = prepared.run(&mut register)?;
			expect_eq!(result.mass().input(), 0.0);
			let before = result.physical_snapshot()?;
			expect_true!(matches!(result.condition(), Err(Error::ZeroSuccess)));
			expect_eq!(register.snapshot()?, before);

			// A positive mass below QuEST's validation epsilon passes
			// admission but fails during native renormalization.
			register.init_pure(&[Complex64::new(1e-30, 0.); 4])?;
			let result = prepared.run(&mut register)?;
			expect_gt!(result.mass().retained(), 0.);
			expect_true!(matches!(
				result.condition(),
				Err(Error::Runtime(quest::Error::Backend { .. }))
			));
			expect_true!(matches!(
				register.snapshot(),
				Err(quest::Error::IndeterminateRegister)
			));
			register.init_zero()?;
			let _ = prepared.run(&mut register)?.condition()?.release();
			Ok(())
		},
	)
}

#[gtest]
fn overlap_restores_its_working_register_after_a_failed_readout() -> googletest::Result<()> {
	support::isolated(
		"overlap_restores_its_working_register_after_a_failed_readout",
		|environment| {
			use quest_compile::{
				MatrixPolicy, NumericalOperator, OracleFragment, QuantumRegionBuilder,
			};
			use quest_qsvt::encoding::{EncodingBuilder, ExplicitUnitaryPremise, LogicalSpace};
			// Deliberately supply a false premise. The three factors give
			// a finite amplitude with an overflowing squared norm at readout.
			let policy = NumericalPolicy::default();
			let scale = Complex64::new(1e60, 0.);
			let zero = Complex64::new(0., 0.);
			let one = Complex64::new(1., 0.);
			let matrix = faer::mat![[scale, zero], [zero, scale]];
			let factor = NumericalOperator::from_view(matrix.as_ref(), MatrixPolicy::default())?;
			let mut body = QuantumRegionBuilder::new(1, 0)?;
			for _ in 0..3 {
				body.numerical(factor.clone(), &[body.qubit(0)?], &[])?;
			}
			let oracle = OracleFragment::builder(body.finish()?.bind(&[])?)
				.matrix_tolerance(1e121)?
				.build()?;
			let encoding = EncodingBuilder::new()
				.oracle(oracle)
				.left(LogicalSpace::coordinates(2, &[0], policy)?)
				.right(LogicalSpace::coordinates(2, &[0], policy)?)
				.normalization(1.)?
				.unitarity_assumption(ExplicitUnitaryPremise::new("invalid for this test")?)
				.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.standard(PhaseSequence::<WxSymmetric>::builder(vec![0.2, 0.2]).build()?)
				.build()?;
			let mut overlap = environment
				.qsvt()
				.transform(transform)
				.overlap()
				.input(vec![one])
				.reference(vec![one])
				.prepare()?;
			for _ in 0..2 {
				verify_that!(
					overlap.run().err().or_fail()?,
					matches_pattern!(Error::Execution {
						stage: eq(&Stage::Readout),
						completed_stages: eq(&3),
						source: matches_pattern!(quest::Error::Value(_)),
					})
				)?;
			}
			Ok(())
		},
	)
}

#[gtest]
fn hadamard_overlap_retains_complex_phase_and_probability_ledger() -> googletest::Result<()> {
	isolated(
		"hadamard_overlap_retains_complex_phase_and_probability_ledger",
		|| {
			let environment = Environment::builder().build()?;
			let value = Complex64::new(0.3, 0.4);
			let matrix = faer::Mat::from_fn(1, 1, |_, _| value);
			let encoding = DenseEncodingBuilder::new(matrix.as_ref(), NumericalPolicy::default())?
				.normalization(1.0)?
				.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.multiplication_odd(quest_qsvt::transform::RouteResponse::<
					quest_qsvt::transform::GramArgument,
				>::imported(
					quest_qsp::ControlSequence::builder()
						.angles(&[std::f64::consts::FRAC_PI_2], &[0.0])?
						.build()?,
				))
				.build()?;
			let expected = transform.materialize_block()?[(0, 0)];
			let mut prepared = environment
				.qsvt()
				.transform(transform)
				.overlap()
				.input(vec![Complex64::new(1.0, 0.0)])
				.reference(vec![Complex64::new(0.0, 1.0)])
				.prepare()?;
			let before = environment.allocated_bytes();
			for _ in 0..3 {
				let observed = prepared.run()?;
				let overlap = Complex64::new(0.0, -1.0).mul(expected);
				expect_that!(observed.overlap().re, near(overlap.re, 2e-12));
				expect_that!(observed.overlap().im, near(overlap.im, 2e-12));
				expect_that!(
					observed.retained_mass(),
					near(1.0_f64.midpoint(expected.norm_sqr()), 2e-12)
				);
				expect_that!(observed.transformed_norm(), near(expected.norm(), 2e-12));
				expect_that!(
					observed.active_mass(),
					near(expected.norm_sqr() / 2.0, 2e-12)
				);
				expect_eq!(environment.allocated_bytes(), before);
			}
			Ok(())
		},
	)
}

#[gtest]
fn complex_isometry_projection_matches_canonical_projector_and_adjoint_decode()
-> googletest::Result<()> {
	isolated(
		"complex_isometry_projection_matches_canonical_projector_and_adjoint_decode",
		|| {
			use quest_qsvt::encoding::{EncodingBuilder, Left, LogicalSpace, Right};
			let environment = Environment::builder().build()?;
			let policy = NumericalPolicy::default();
			let matrix = faer::Mat::from_fn(1, 1, |_, _| Complex64::new(0.3, 0.4));
			let source = DenseEncodingBuilder::new(matrix.as_ref(), policy)?
				.normalization(1.0)?
				.build()?;
			let basis = faer::Mat::from_fn(2, 1, |r, _| {
				if r == 0 {
					Complex64::new(std::f64::consts::FRAC_1_SQRT_2, 0.0)
				} else {
					Complex64::new(0.0, std::f64::consts::FRAC_1_SQRT_2)
				}
			});
			let projector =
				faer::Mat::from_fn(2, 2, |r, c| basis[(r, 0)].mul(basis[(c, 0)].conj()));
			let encoding = EncodingBuilder::new()
				.oracle(source.oracle().clone())
				.left(LogicalSpace::<Left>::from_dense_projector(
					projector.as_ref(),
					basis.as_ref(),
					policy,
				)?)
				.right(LogicalSpace::<Right>::from_isometry(
					basis.as_ref(),
					policy,
				)?)
				.normalization(1.0)?
				.build()?;
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.standard(PhaseSequence::<WxSymmetric>::builder(vec![0.2, 0.2]).build()?)
				.build()?;
			let expected = transform.materialize_block()?;
			let embedding = transform.input().materialize_isometry(2, policy)?;
			let amplitudes: Vec<_> = (0..embedding.nrows()).map(|r| embedding[(r, 0)]).collect();
			let mut prepared = environment.qsvt().transform(transform.clone()).prepare()?;
			let mut register = environment.state_vector(QubitCount::new(2)?)?;
			register.init_pure(&amplitudes)?;
			let result = prepared.run(&mut register)?;
			let actual = result.logical_snapshot()?;
			expect_that!(actual[(0, 0)].re, near(expected[(0, 0)].re, 2e-12));
			expect_that!(actual[(0, 0)].im, near(expected[(0, 0)].im, 2e-12));
			expect_that!(
				result.mass().retained(),
				near(expected[(0, 0)].norm_sqr(), 2e-12)
			);
			// The overlap packs its vectors through the same dense isometries.
			let observed = environment
				.qsvt()
				.transform(transform)
				.overlap()
				.input(vec![Complex64::new(1.0, 0.0)])
				.reference(vec![Complex64::new(0.0, 1.0)])
				.prepare()?
				.run()?;
			let overlap = Complex64::new(0.0, -1.0).mul(expected[(0, 0)]);
			expect_that!(observed.overlap().re, near(overlap.re, 2e-12));
			expect_that!(observed.overlap().im, near(overlap.im, 2e-12));
			Ok(())
		},
	)
}
