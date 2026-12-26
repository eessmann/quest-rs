//! The native transform executor on a plain `Environment`, against the portable
//! reference on the whole register.
#![cfg(feature = "qsvt")]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "registers of at most 1024 amplitudes, and fixed small degrees"
)]
#[path = "support/envelope_components.rs"]
mod envelope_components;
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::qsvt::{
	Error,
	matching::PreparedMatching,
	matching_lcu::{MatchingLcuLimits, PreparedMatchingLcu},
	source_transform::{
		Applied, Controls, ExecutionEnvelope, ExecutionLimits, PreparedSource,
		PreparedSourceTransform, TransformLimits,
	},
};
use quest::{Complex64, Environment, QubitCount};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::{CyclicPartition, MatchingEncoding, MatchingShard};
use quest_qsvt::reciprocal::{ReciprocalPolynomial, SpectralBounds, SpectralEvidence};
use quest_qsvt::replay::{ReplayEncoding, ReplayTransform, TransformSchedule};
use support::{DEGREE, Layout};

fn compare<'env, S>(
	environment: &'env Environment,
	prepared: &mut PreparedSourceTransform<'env, S>,
	portable: &ReplayTransform<impl ReplayEncoding>,
	layout: &Layout,
	children_per_query: usize,
) -> Result<()>
where
	S: PreparedSource<'env, Context = Environment>,
{
	let mut register = environment.state_vector(layout.count)?;
	support::differential(
		&mut register,
		(layout.count, &layout.transform(), layout.controls()?),
		|block, adjoint| portable.apply_reference(block, adjoint, NumericalPolicy::default()),
		|| environment.allocated_bytes(),
		|register, adjoint, controls| prepared.apply(register, adjoint, controls),
		|Applied { telemetry, .. }| {
			// Nothing is routed on one process, but queries and children are real.
			verify_that!(telemetry.exact, eq(true))?;
			verify_that!(telemetry.source_queries, eq(DEGREE))?;
			verify_that!(telemetry.child_events, eq(DEGREE * children_per_query))?;
			verify_that!(telemetry.routing.point_to_point_sent_bytes, eq(0))?;
			verify_that!(telemetry.routing.coordination_calls, eq(0))
		},
	)
}

/// The convenience's register has no spectator, so it runs without outer controls; the
/// same transform on a wider register covers those.
#[gtest]
fn a_matching_in_the_standard_layout_matches_the_reference() -> Result<()> {
	support::isolated(
		"a_matching_in_the_standard_layout_matches_the_reference",
		|environment| {
			let portable = support::transform(support::matching(0, 1.)?)?;
			let mut prepared =
				environment.prepare_matching_transform(&portable, TransformLimits::default())?;
			let width = portable.encoding().num_qubits();
			verify_that!(prepared.num_qubits().get(), eq(width + 1))?;
			let targets: Vec<_> = (0..width).collect();
			verify_that!(prepared.source().targets(), eq(targets.as_slice()))?;
			let mut register = environment.state_vector(prepared.num_qubits())?;
			let layout: Vec<_> = (0..=width).collect();
			support::differential(
				&mut register,
				(prepared.num_qubits(), &layout, [Controls::NONE; 3]),
				|block, adjoint| {
					portable.apply_reference(block, adjoint, NumericalPolicy::default())
				},
				|| environment.allocated_bytes(),
				|register, adjoint, controls| prepared.apply(register, adjoint, controls),
				|applied| verify_that!(applied.telemetry.source_queries, eq(DEGREE)),
			)
		},
	)
}

#[gtest]
fn a_failed_source_transform_blocks_its_register_until_reinitialized() -> Result<()> {
	support::isolated(
		"a_failed_source_transform_blocks_its_register_until_reinitialized",
		|environment| {
			let portable = support::transform(support::matching(0, 1.)?)?;
			let mut prepared =
				environment.prepare_matching_transform(&portable, TransformLimits::default())?;
			let mut register = environment.state_vector(prepared.num_qubits())?;
			// A finite input overflows at the response Hadamard. The native
			// projector then refuses to write the nonfinite amplitudes.
			register.init_pure(&vec![Complex64::new(f64::MAX, 0.); register.dimension()])?;
			prepared.admit(&register, false, Controls::NONE)?;
			expect_true!(matches!(
				prepared.apply(&mut register, false, Controls::NONE),
				Err(Error::Runtime(quest::Error::Backend { .. }))
			));
			expect_true!(matches!(
				register.total_probability(),
				Err(quest::Error::IndeterminateRegister)
			));
			expect_true!(matches!(
				prepared.source().admit(&register, false, Controls::NONE),
				Err(Error::Runtime(quest::Error::IndeterminateRegister))
			));
			expect_true!(matches!(
				prepared.apply(&mut register, true, Controls::NONE),
				Err(Error::Runtime(quest::Error::IndeterminateRegister))
			));
			register.init_zero()?;
			prepared.apply(&mut register, false, Controls::NONE)?;
			expect_that!(register.total_probability()?, near(1., support::TOLERANCE));
			Ok(())
		},
	)
}

/// Reversed targets, the response on qubit 0, and one spectator above the source.
#[gtest]
fn a_remapped_matching_matches_the_reference() -> Result<()> {
	support::isolated("a_remapped_matching_matches_the_reference", |environment| {
		let portable = support::transform(support::matching(0, 1.)?)?;
		let width = portable.encoding().num_qubits();
		let layout = Layout {
			count: QubitCount::new(width + 2)?,
			targets: (1..=width).rev().collect(),
			selectors: vec![],
			response: 0,
			outer: width + 1,
		};
		let source = prepare_matching(environment, portable.encoding(), &layout)?;
		let mut prepared = PreparedSourceTransform::prepare(
			source,
			layout.response,
			portable.schedule().clone(),
			TransformLimits::default(),
		)?;
		compare(environment, &mut prepared, &portable, &layout, 1)
	})
}

fn prepare_matching<'env>(
	environment: &'env Environment,
	encoding: &MatchingEncoding,
	layout: &Layout,
) -> Result<PreparedMatching<'env>> {
	Ok(environment.prepare_matching(
		support::shard(encoding, 0, 1)?,
		layout.count,
		layout.targets.clone(),
		ExecutionLimits::default(),
	)?)
}
fn prepare_weighted_sum<'env>(
	environment: &'env Environment,
	terms: &[(Complex64, MatchingEncoding)],
	layout: &Layout,
	limits: MatchingLcuLimits,
) -> Result<PreparedMatchingLcu<'env, Environment>> {
	let children = terms
		.iter()
		.map(|(weight, encoding)| Ok((*weight, prepare_matching(environment, encoding, layout)?)))
		.collect::<Result<Vec<_>>>()?;
	Ok(environment.prepare_matching_lcu(children, layout.selectors.clone(), limits)?)
}

#[gtest]
fn a_weighted_sum_of_three_matchings_matches_the_reference() -> Result<()> {
	support::isolated(
		"a_weighted_sum_of_three_matchings_matches_the_reference",
		|environment| compare_weighted_sum(environment, false),
	)
}
#[gtest]
fn a_weighted_sum_with_zero_and_underflowing_weights_matches_the_reference() -> Result<()> {
	support::isolated(
		"a_weighted_sum_with_zero_and_underflowing_weights_matches_the_reference",
		|environment| compare_weighted_sum(environment, true),
	)
}
fn compare_weighted_sum(environment: &Environment, edge: bool) -> Result<()> {
	let terms = support::terms(edge)?;
	let layout = support::weighted_layout()?;
	let source = prepare_weighted_sum(environment, &terms, &layout, MatchingLcuLimits::default())?;
	let portable = support::transform(support::weighted_sum(terms)?)?;
	let mut prepared = PreparedSourceTransform::prepare(
		source,
		layout.response,
		portable.schedule().clone(),
		TransformLimits::default(),
	)?;
	// The term of weight zero is never queried; the one that underflows still is.
	let children = if edge { 4 } else { 3 };
	compare(environment, &mut prepared, &portable, &layout, children)
}

/// The three-term weighted sum's transform.
fn weighted_transform(
	environment: &Environment,
	source_limits: ExecutionLimits,
	limits: ExecutionLimits,
) -> Result<PreparedSourceTransform<'_, PreparedMatchingLcu<'_, Environment>>> {
	let terms = support::terms(false)?;
	let layout = support::weighted_layout()?;
	let source = prepare_weighted_sum(
		environment,
		&terms,
		&layout,
		MatchingLcuLimits {
			execution: source_limits,
			..MatchingLcuLimits::default()
		},
	)?;
	let portable = support::transform(support::weighted_sum(terms)?)?;
	Ok(PreparedSourceTransform::prepare(
		source,
		layout.response,
		portable.schedule().clone(),
		TransformLimits {
			execution: limits,
			..TransformLimits::default()
		},
	)?)
}

#[gtest]
fn a_rejected_apply_leaves_the_register_and_the_ledger_unchanged() -> Result<()> {
	support::isolated(
		"a_rejected_apply_leaves_the_register_and_the_ledger_unchanged",
		|environment| {
			let layout = support::weighted_layout()?;
			let mut prepared = weighted_transform(
				environment,
				ExecutionLimits::default(),
				ExecutionLimits::default(),
			)?;
			let bytes = || environment.allocated_bytes();

			let mut wide = environment.state_vector(QubitCount::new(layout.count.get() + 1)?)?;
			wide.init_zero()?;
			let error = support::rejection(&mut wide, bytes, |register| {
				prepared.apply(register, false, Controls::NONE)
			})?;
			verify_that!(
				matches!(error, Error::Runtime(quest::Error::RegisterMismatch)),
				eq(true)
			)?;
			drop(wide);

			let mut register = environment.state_vector(layout.count)?;
			register.init_pure(&support::state(layout.count))?;
			for qubit in layout.transform().into_iter().chain([layout.count.get()]) {
				let controls = Controls::new(1 << qubit, 0)?;
				support::rejection(&mut register, bytes, |register| {
					prepared.admit(register, false, controls)
				})?;
				support::rejection(&mut register, bytes, |register| {
					prepared.apply(register, true, controls)
				})?;
			}
			Ok(())
		},
	)
}

/// Every component this context uses is checked, and names itself; a ceiling equal to
/// the envelope still admits.
#[gtest]
fn an_apply_over_its_ceiling_is_rejected_before_it_starts() -> Result<()> {
	support::isolated(
		"an_apply_over_its_ceiling_is_rejected_before_it_starts",
		|environment| {
			let count = support::weighted_layout()?.count;
			let mut register = environment.state_vector(count)?;
			register.init_pure(&support::state(count))?;
			let envelope = |limits| -> Result<_> {
				let prepared = weighted_transform(environment, ExecutionLimits::default(), limits)?;
				Ok(prepared.admit(&register, false, Controls::NONE)?)
			};
			let ceiling = envelope(ExecutionLimits::default())?;
			verify_that!(envelope(ExecutionLimits { ceiling })?, eq(ceiling))?;
			let mut checked = vec![];
			for (name, component) in envelope_components::COMPONENTS {
				let mut below: ExecutionEnvelope = ceiling;
				let Some(value) = component(&mut below).checked_sub(1) else {
					continue;
				};
				*component(&mut below) = value;
				let mut prepared = weighted_transform(
					environment,
					ExecutionLimits::default(),
					ExecutionLimits { ceiling: below },
				)?;
				let error = support::rejection(
					&mut register,
					|| environment.allocated_bytes(),
					|register| prepared.apply(register, false, Controls::NONE),
				)?;
				verify_that!(
					error,
					matches_pattern!(Error::Ceiling {
						component: eq(&name),
						..
					})
				)?;
				checked.push(name);
			}
			// A single process routes nothing, so its traffic is zero. The matching's cost
			// model still allows it the router's own agreements.
			verify_that!(
				checked,
				eq(&vec![
					"rank work",
					"aggregate work",
					"native dispatches",
					"control calls",
					"live peak bytes"
				])
			)
		},
	)
}

#[gtest]
fn a_parts_own_limits_govern_only_its_standalone_apply() -> Result<()> {
	support::isolated(
		"a_parts_own_limits_govern_only_its_standalone_apply",
		|environment| {
			let nothing = ExecutionLimits {
				ceiling: ExecutionEnvelope::default(),
			};
			let count = support::weighted_layout()?.count;
			let mut register = environment.state_vector(count)?;
			register.init_pure(&support::state(count))?;
			let mut prepared =
				weighted_transform(environment, nothing, ExecutionLimits::default())?;
			let alone = prepared.source().admit(&register, false, Controls::NONE);
			verify_that!(matches!(alone, Err(Error::Ceiling { .. })), eq(true))?;
			prepared.apply(&mut register, false, Controls::NONE)?;
			Ok(())
		},
	)
}

/// A rejected preparation drops the source it consumed after its step, since a drop
/// during admission would abort, and gives back everything the source was charged.
#[gtest]
fn a_rejected_preparation_gives_back_its_source() -> Result<()> {
	support::isolated(
		"a_rejected_preparation_gives_back_its_source",
		|environment| {
			let encoding = support::matching(0, 1.)?;
			let other = support::transform(support::matching(1, 1.)?)?;
			let schedule = support::transform(encoding.clone())?.schedule().clone();
			let width = encoding.num_qubits();
			let layout = Layout {
				count: QubitCount::new(width + 2)?,
				targets: (0..width).collect(),
				selectors: vec![],
				response: width,
				outer: width + 1,
			};
			let limits = TransformLimits::default();
			let shallow = TransformLimits {
				max_degree: DEGREE - 1,
				..limits
			};
			let cases: [(&str, usize, &TransformSchedule, TransformLimits); 5] = [
				("another source's schedule", width, other.schedule(), limits),
				("the response on the flag", 0, &schedule, limits),
				("the response on a target", width - 1, &schedule, limits),
				(
					"the response off the register",
					width + 2,
					&schedule,
					limits,
				),
				("a degree above the limit", width, &schedule, shallow),
			];
			let before = environment.allocated_bytes();
			for (name, response, schedule, limits) in cases {
				let source = prepare_matching(environment, &encoding, &layout)?;
				verify_that!(environment.allocated_bytes(), gt(before))?;
				let first = support::next_sequence(environment)?;
				let rejected =
					PreparedSourceTransform::prepare(source, response, schedule.clone(), limits);
				verify_that!(rejected.is_err(), eq(true))
					.with_failure_message(|| name.to_owned())?;
				verify_that!(environment.allocated_bytes(), eq(before))?;
				verify_that!(support::next_sequence(environment)?, eq(first + 2))?;
			}
			Ok(())
		},
	)
}

/// One top-level call is one step, however many queries it makes. Nothing can then
/// reject after the register has changed (issue #21).
#[gtest]
fn an_admit_and_an_apply_each_consume_one_sequence_number() -> Result<()> {
	support::isolated(
		"an_admit_and_an_apply_each_consume_one_sequence_number",
		|environment| {
			let count = support::weighted_layout()?.count;
			let mut prepared = weighted_transform(
				environment,
				ExecutionLimits::default(),
				ExecutionLimits::default(),
			)?;
			let mut register = environment.state_vector(count)?;
			register.init_zero()?;
			let first = support::next_sequence(environment)?;
			prepared.admit(&register, false, Controls::NONE)?;
			verify_that!(support::next_sequence(environment)?, eq(first + 2))?;
			prepared.apply(&mut register, false, Controls::NONE)?;
			verify_that!(support::next_sequence(environment)?, eq(first + 4))?;
			prepared.source().admit(&register, false, Controls::NONE)?;
			verify_that!(support::next_sequence(environment)?, eq(first + 6))
		},
	)
}

/// An analytic oracle for the 2×2 block .625I + .125iX, on fixed 32-amplitude states.
#[gtest]
fn independently_known_blocks_and_inverse() -> Result<()> {
	support::isolated(
		"independently_known_blocks_and_inverse",
		known_blocks_and_inverse,
	)
}
#[allow(
	clippy::too_many_lines,
	reason = "one environment checks the Chebyshev recurrence and then the inverse"
)]
fn known_blocks_and_inverse(env: &Environment) -> Result<()> {
	let p = NumericalPolicy::default();
	let count = QubitCount::new(5)?;
	let make_source = || -> quest::qsvt::Result<_> {
		let mut terms = Vec::new();
		for (weight, flip) in [
			(Complex64::new(0.5, 0.), false),
			(Complex64::new(0., -0.125), true),
			(Complex64::new(0.125, 0.), false),
		] {
			let matrix = SparseMatrix::from_triplets(
				2,
				2,
				SparseFormat::Csr,
				(0..2)
					.map(|i| (i, if flip { 1 - i } else { i }, Complex64::new(1., 0.)))
					.collect(),
				SparseLimits::default(),
			)
			.map_err(quest_qsvt::Error::from)?;
			let model = MatchingEncoding::from_sparse(&matrix, p)?;
			terms.push((
				weight,
				env.prepare_matching(
					MatchingShard::from_encoding(&model, CyclicPartition::new(0, 1)?, p)?,
					count,
					vec![0, 1],
					ExecutionLimits::default(),
				)?,
			));
		}
		env.prepare_matching_lcu(terms, vec![2, 3], MatchingLcuLimits::default())
	};
	let mut state = env.state_vector(count)?;
	let sigma = 0.625_f64.hypot(0.125);
	for degree in [1, 3, 5] {
		let source = make_source()?;
		let alpha = source.plan().descriptor().normalization;
		let descriptor = source.plan().descriptor().clone();
		expect_true!(descriptor.errors.preparation.is_none());
		expect_true!(descriptor.errors.encoding.is_none());
		let mut angles = vec![0.; degree + 1];
		angles[0] = std::f64::consts::FRAC_PI_4;
		angles[degree] = std::f64::consts::FRAC_PI_4;
		let phases = PhaseSequence::<WxSymmetric>::builder(angles).build()?;
		let schedule = TransformSchedule::from_phase_sequence(descriptor, phases, p)?;
		expect_true!(schedule.projector_response_bound().is_none());
		let mut prepared =
			PreparedSourceTransform::prepare(source, 4, schedule, TransformLimits::default())?;
		// Independently T_n(x)=2xT_(n-1)(x)-T_(n-2)(x), without replay/QSP expected gates.
		let x = sigma / alpha;
		let (mut previous, mut current) = (1., x);
		for _ in 2..=degree {
			let next = (2. * x).mul_add(current, -previous);
			previous = current;
			current = next;
		}
		for column in 0..2 {
			let mut input = vec![Complex64::new(0., 0.); 32];
			input[column << 1] = Complex64::new(1., 0.);
			state.init_pure(&input)?;
			let applied = prepared.apply(&mut state, false, Controls::NONE)?;
			expect_eq!(applied.telemetry.source_queries, degree);
			let output = state.amplitudes(0, 32)?;
			let factor = current / sigma;
			for row in 0..2 {
				let expected = if row == column {
					Complex64::new(0.625 * factor, 0.)
				} else {
					Complex64::new(0., -0.125 * factor)
				};
				expect_true!((output[row << 1] - expected).norm() < 3e-12);
			}
			expect_true!(
				current
					.mul_add(-current, output[0].norm_sqr() + output[2].norm_sqr())
					.abs()
					< 5e-12
			);
			expect_true!((output.iter().map(Complex64::norm_sqr).sum::<f64>() - 1.).abs() < 5e-12);
		}
	}
	let source = make_source()?;
	let alpha = source.plan().descriptor().normalization;
	let spectrum = SpectralBounds::new(
		sigma,
		sigma,
		SpectralEvidence::Analytic {
			description: "A=.625I+.125iX; A†A=(.625²+.125²)I, both coordinates in range".into(),
		},
	)?;
	let polynomial = ReciprocalPolynomial::geometric(&spectrum, alpha, 1e-3, 255, p)?;
	let frozen = polynomial.synthesize(quest_qsp::Policy::default())?;
	let schedule = TransformSchedule::from_phase_sequence(
		source.plan().descriptor().clone(),
		frozen.phase_sequence(),
		p,
	)?;
	// Neither a synthesis diagnostic nor measured state success establishes uniform execution error.
	expect_true!(schedule.projector_response_bound().is_none());
	expect_true!(schedule.descriptor().errors.encoding.is_none());
	let mut prepared =
		PreparedSourceTransform::prepare(source, 4, schedule, TransformLimits::default())?;
	let mut input = vec![Complex64::new(0., 0.); 32];
	input[0] = Complex64::new(1., 0.);
	state.init_pure(&input)?;
	prepared.apply(&mut state, false, Controls::NONE)?;
	let output = state.amplitudes(0, 32)?;
	let scale = polynomial.physical_rescaling(1.)?;
	let denominator = sigma.powi(2);
	let expected = [
		Complex64::new(0.625 / denominator, 0.),
		Complex64::new(0., -0.125 / denominator),
	];
	for (row, expected) in expected.into_iter().enumerate() {
		expect_true!((output[row << 1] * scale - expected).norm() < 0.01);
	}
	let success = output[0].norm_sqr() + output[2].norm_sqr();
	expect_true!(success > 0.);
	expect_true!(success < 1.);
	expect_true!((output.iter().map(Complex64::norm_sqr).sum::<f64>() - 1.).abs() < 5e-12);
	// This is empirical inverse evidence. A conditional residual bound remains unavailable
	// because source/preparation/native/RHS uniform error premises have not been certified.
	Ok(())
}
