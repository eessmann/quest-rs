#![cfg(feature = "distributed")]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::too_many_lines,
	reason = "Small independent full-register probability and collective failure checks"
)]
use googletest::prelude::*;
use quest::collective::{CollectiveEnvironment, MpiRuntime};
use quest_cfd::{
	CfdError,
	histories::distributed_history::{
		DistributedHistoryLimits, DistributedHistoryOutcome, ProbabilityReadoutLimits,
		ProbabilityReadoutRequest, prepare_history_inverse,
	},
	histories::stream_history::{HistoryStreamLimits, TemporalHistoryRecipe},
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	readout::coordinate_values::{QueryCosts, StoredAmplitudes},
	readout::probability_observation::{
		DiagonalRange, HistoryProjection, SamplingRequest, plan_sampling,
	},
};
use quest_numerics::Complex64;
mod support;
use support::{FREE, Still, TestObservable, layout};
#[gtest]
fn probability_observation_preserves_all_branches_and_collective_admission() -> Result<()> {
	if std::env::var_os("QUEST_PROBABILITY_CHILD").is_none() {
		for (ranks, split) in [(1, 0), (2, 0), (4, 0), (4, 1)] {
			let status = quest_test_support::mpi::MpiTest::new(
				usize::try_from(ranks)?,
				std::time::Duration::from_secs(120),
			)?
			.args([
				"--exact",
				"probability_observation_preserves_all_branches_and_collective_admission",
				"--nocapture",
				"--test-threads=1",
			])
			.env("QUEST_PROBABILITY_CHILD", "1")
			.env("QUEST_PROBABILITY_SPLIT", split.to_string())
			.status()?;
			verify_true!(status.success())
				.with_failure_message(|| format!("ranks={ranks} split={split}"))?;
		}
		return Ok(());
	}
	let rt = MpiRuntime::initialize()?;
	let world = rt.world()?;
	quest_test_support::mpi::assert_rank_count(world.size())?;
	let comm = if std::env::var("QUEST_PROBABILITY_SPLIT").as_deref() == Ok("1") {
		world.split_power_of_two(2)?
	} else {
		world.duplicate()?
	};
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(quest::MemoryBudget::new(16 * 1024 * 1024))
		.build()?;
	let history = TemporalHistoryRecipe::new(
		&Still { dimension: 3 },
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		HistoryStreamLimits::default(),
	)?;
	let spectral = quest_qsvt::reciprocal::SpectralBounds::new(
		0.5,
		1.,
		quest_qsvt::reciprocal::SpectralEvidence::CallerPremise {
			description: "test zero-generator temporal matrix only".into(),
		},
	)?;
	let DistributedHistoryOutcome::Prepared(prepared) = prepare_history_inverse(
		&env,
		&history,
		&StoredAmplitudes::new(&[Complex64::new(1., 0.); 3]),
		&spectral,
		DistributedHistoryLimits {
			approximation_tolerance: 0.1,
			certification: None,
			..Default::default()
		},
	)?
	else {
		return fail!("expected a prepared history inverse");
	};
	let mut state = env.state_vector_local(prepared.qubit_count())?;
	let local = state.deployment().local_amplitudes();
	let start = state.deployment().rank() * local;
	let special = [
		(0, 0.1_f64),
		(6, 0.2),
		(8, 0.3),
		(12, 0.1),
		(1, 0.15),
		(32, 0.15),
	];
	let values = (start..start + local)
		.map(|i| {
			Complex64::new(
				special
					.iter()
					.find(|(j, _)| *j == i)
					.map_or(0., |(_, p)| p.sqrt()),
				0.,
			)
		})
		.collect::<Vec<_>>();
	state.write_local_amplitudes(0, &values)?;
	let node = history.layout().node(0, 1)?;
	verify_eq!(node.layout(), prepared.layout())?;
	let request = ProbabilityReadoutRequest {
		projection: HistoryProjection::TemporalNode(node),
		limits: ProbabilityReadoutLimits {
			chunk_amplitudes: 7,
			..Default::default()
		},
	};
	let range = DiagonalRange::new(1., 3.)?;
	let mut observable = TestObservable::new(3, range, |i| Ok(Some(if i == 0 { 1. } else { 3. })))
		.costing(QueryCosts {
			query_work: 17,
			..FREE
		});
	observable.selection_work = 5;
	let before = env.view().allocated_bytes();
	let got = prepared.reduce_probability_observable(&state, request, &observable)?;
	verify_lt!((got.total_probability_mass - 1.).abs(), 1e-13)?;
	verify_lt!((got.inverse_success_probability - 0.6).abs(), 1e-13)?;
	verify_lt!((got.selected_probability - 0.5).abs(), 1e-13)?;
	verify_lt!(
		(got.selected_probability_given_inverse.or_fail()? - 5. / 6.).abs(),
		1e-13
	)?;
	verify_lt!((got.weighted_first_moment - 1.1).abs(), 1e-13)?;
	verify_lt!((got.weighted_second_moment - 2.9).abs(), 1e-13)?;
	verify_lt!((got.conditional_expectation.or_fail()? - 2.2).abs(), 1e-13)?;
	verify_lt!((got.conditional_variance.or_fail()? - 0.96).abs(), 1e-13)?;
	let scale = prepared.report().physical_rescaling;
	verify_lt!(
		(got.physical_scaled_quadratic_functional / (scale * scale) - 1.1).abs(),
		1e-13
	)?;
	verify_eq!(env.view().allocated_bytes(), before)?;
	verify_eq!(state.read_local_amplitudes(0, local)?, values)?;
	for limits in [
		ProbabilityReadoutLimits {
			max_work: got.resources.work_bound - 1,
			..request.limits
		},
		ProbabilityReadoutLimits {
			max_transport_bytes: got.resources.transport_byte_bound - 1,
			..request.limits
		},
		ProbabilityReadoutLimits {
			max_bytes: got.resources.local_extra_bytes - 1,
			..request.limits
		},
	] {
		verify_true!(
			prepared
				.reduce_probability_observable(
					&state,
					ProbabilityReadoutRequest { limits, ..request },
					&observable
				)
				.is_err()
		)?;
		verify_eq!(env.view().allocated_bytes(), before)?;
	}
	verify_true!(
		prepared
			.reduce_probability_observable(
				&state,
				request,
				&TestObservable::new(3, range, |i| Ok(Some(if i == 0 { 4. } else { 2. })))
			)
			.is_err()
	)?;
	verify_true!(
		prepared
			.reduce_probability_observable(
				&state,
				request,
				&TestObservable::new(3, range, |i| if i == 0 {
					Err(CfdError::InvalidInput("one owner error"))
				} else {
					Ok(Some(2.))
				})
			)
			.is_err()
	)?;
	let wrong = layout(2, &TemporalGrid::new(0.1, 1, TemporalOrder::Dg2)?)?;
	verify_ne!(wrong, prepared.layout())?;
	verify_true!(
		prepared
			.reduce_probability_observable(
				&state,
				ProbabilityReadoutRequest {
					projection: HistoryProjection::TemporalNode(wrong.node(0, 1)?),
					..request
				},
				&observable
			)
			.is_err()
	)?;

	// Changing an observable between the two passes is collectively rejected.
	let changed = std::cell::Cell::new(false);
	verify_true!(
		prepared
			.reduce_probability_observable(
				&state,
				request,
				&TestObservable::new(3, range, |i| {
					let first = i == 0 && !changed.replace(true);
					Ok(Some(if first { 1. } else { 2. }))
				})
			)
			.is_err()
	)?;
	// Probability conditioning is separate from raw amplitudes and inverse scale.
	let doubled = values.iter().map(|z| 2. * z).collect::<Vec<_>>();
	state.write_local_amplitudes(0, &doubled)?;
	let scaled = prepared.reduce_probability_observable(&state, request, &observable)?;
	verify_lt!((scaled.total_probability_mass - 4.).abs(), 1e-12)?;
	verify_lt!(
		(scaled.selected_probability - got.selected_probability).abs(),
		1e-13
	)?;
	verify_lt!(
		(scaled.conditional_expectation.or_fail()? - 2.2).abs(),
		1e-13
	)?;
	verify_lt!(
		(scaled.physical_scaled_quadratic_functional / got.physical_scaled_quadratic_functional
			- 4.)
			.abs(),
		1e-12
	)?;
	state.write_local_amplitudes(0, &values)?;
	let plan = plan_sampling(
		&SamplingRequest {
			absolute_error: 0.1,
			failure_probability: 0.05,
			joint_success_lower_bound: 0.1,
			success_bound_provenance: "independent hypothetical caller bound; not this simulator result",
			max_selected_shots: 1_000_000,
			max_attempted_shots: 100_000_000,
			max_provenance_bytes: 4096,
			systematic_bias_bound: None,
		},
		range,
	)?;
	let cost = prepared.sampling_cost(&plan, &observable)?;
	verify_eq!(cost.attempted_state_preparations, plan.attempted_shots)?;
	verify_eq!(
		cost.inverse_matching_oracle_calls,
		plan.attempted_shots
			.checked_mul(u64::try_from(prepared.report().polynomial_degree)?)
			.or_fail()?
	)?;
	verify_eq!(
		cost.classical_selected_sample_work,
		plan.selected_shots.checked_mul(17).or_fail()?
	)?;
	verify_false!(cost.quantum_measurements_executed)?;
	let empty = prepared.reduce_probability_observable(
		&state,
		request,
		&TestObservable::new(3, range, |_| Ok(None)),
	)?;
	verify_true!(empty.conditional_expectation.is_none() && empty.conditional_variance.is_none())?;
	verify_eq!(env.view().allocated_bytes(), before)?;
	Ok(())
}
