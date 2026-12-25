//! Every collective consumer admits, agrees and reports the recipe or observable it receives.
#![cfg(feature = "distributed")]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic,
	clippy::panic_in_result_fn,
	clippy::unnecessary_wraps,
	reason = "Tiny MPI fixtures, exact budget arithmetic, deliberately misbehaving observables and functions with a recipe's fallible signature"
)]
use quest::{
	MemoryBudget,
	collective::{CollectiveEnvironment, MpiRuntime},
};
use quest_cfd::{
	CfdError,
	histories::distributed_history::{
		DistributedHistoryLimits, DistributedHistoryOutcome, PreparedHistoryInverse,
		ProbabilityReadoutLimits, ProbabilityReadoutRequest, TemporalReadoutLimits,
		prepare_history_inverse,
	},
	histories::stream_history::{HistoryStreamLimits, TemporalHistoryRecipe},
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	readout::coordinate_values::{
		AmplitudeRecipe, BasisIndicator, ConstantObservable, CoordinateObservable, QueryCosts,
		StoredAmplitudes,
	},
	readout::probability_observation::{
		DiagonalRange, HistoryProjection, SamplingRequest, plan_sampling,
	},
	readout::temporal_encoding::{TemporalEncoding, TemporalEncodingLimits},
	readout::temporal_observation::{TemporalInterpolation, TemporalInterpolationLimits},
};
use quest_numerics::Complex64;
use quest_qsvt::reciprocal::{SpectralBounds, SpectralEvidence};
mod support;
use support::{FREE, Still, TestObservable, TestRecipe, layout};

type Checked = Result<(), Box<dyn std::error::Error>>;
const CHILD: &str = "QUEST_COORDINATE_VALUES_CHILD";
const NATIVE_BYTES: usize = 16 * 1024 * 1024;
/// Coordinates of the test history, which has two temporal nodes and so six rows.
const COORDINATES: usize = 3;
const ROWS: usize = 6;

/// This test alone, to run again as an MPI child.
fn child(
	test: &str,
	ranks: usize,
) -> Result<quest_test_support::mpi::MpiTest, Box<dyn std::error::Error>> {
	let mut child =
		quest_test_support::mpi::MpiTest::new(ranks, std::time::Duration::from_secs(120))?;
	child
		.args(["--exact", test, "--nocapture", "--test-threads=1"])
		.env(CHILD, "1");
	Ok(child)
}
fn rank(env: &CollectiveEnvironment<'_, '_>) -> Result<usize, std::num::TryFromIntError> {
	env.rank().try_into()
}
fn ranks(env: &CollectiveEnvironment<'_, '_>) -> Result<usize, std::num::TryFromIntError> {
	env.size().try_into()
}
/// Run a test's body on one rank and on two.
fn collective(test: &str, body: impl FnOnce(&CollectiveEnvironment<'_, '_>) -> Checked) -> Checked {
	if std::env::var_os(CHILD).is_none() {
		for ranks in [1, 2] {
			assert!(
				child(test, ranks)?.status()?.success(),
				"{test} on {ranks} ranks"
			);
		}
		return Ok(());
	}
	in_child(body)
}
fn in_child(body: impl FnOnce(&CollectiveEnvironment<'_, '_>) -> Checked) -> Checked {
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(comm.size())?;
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(MemoryBudget::new(NATIVE_BYTES))
		.build()?;
	body(&env)
}
fn temporal_grid() -> Result<TemporalGrid, CfdError> {
	TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)
}
fn quick() -> DistributedHistoryLimits {
	DistributedHistoryLimits {
		approximation_tolerance: 0.1,
		certification: None,
		..Default::default()
	}
}
fn prepare<'env, 'comm, 'runtime>(
	env: &'env CollectiveEnvironment<'comm, 'runtime>,
	initial: &impl AmplitudeRecipe,
	limits: DistributedHistoryLimits,
) -> Result<DistributedHistoryOutcome<'env, 'comm, 'runtime>, CfdError> {
	prepare_history_inverse(
		env,
		&TemporalHistoryRecipe::new(
			&Still {
				dimension: COORDINATES,
			},
			&temporal_grid()?,
			HistoryStreamLimits::default(),
		)?,
		initial,
		&SpectralBounds::new(
			0.5,
			1.,
			SpectralEvidence::CallerPremise {
				description: "zero-dynamics DG1 temporal matrix".into(),
			},
		)?,
		limits,
	)
}
fn prepared<'env, 'comm, 'runtime>(
	env: &'env CollectiveEnvironment<'comm, 'runtime>,
	limits: DistributedHistoryLimits,
) -> Result<PreparedHistoryInverse<'env, 'comm, 'runtime>, CfdError> {
	let ones = [Complex64::new(1., 0.); COORDINATES];
	match prepare(env, &StoredAmplitudes::new(&ones), limits)? {
		DistributedHistoryOutcome::Prepared(prepared) => Ok(prepared),
		DistributedHistoryOutcome::ZeroRhs { .. } => Err(CfdError::Assembly("zero test RHS")),
	}
}
/// A zero recipe is queried in full, and then returns before any quantum construction.
const fn zero(_: usize) -> Result<Complex64, CfdError> {
	Ok(Complex64::new(0., 0.))
}
const fn half(_: usize) -> Result<Option<f64>, CfdError> {
	Ok(Some(0.5))
}
/// The smallest budget that is admitted, when every larger budget is admitted too.
fn smallest_admitted(admitted: impl Fn(usize) -> bool) -> usize {
	let (mut rejected, mut enough) = (0, 512 * 1024 * 1024);
	assert!(admitted(enough));
	while enough - rejected > 1 {
		let middle = usize::midpoint(rejected, enough);
		if admitted(middle) {
			enough = middle;
		} else {
			rejected = middle;
		}
	}
	enough
}

#[test]
fn preparation_admits_the_initial_recipe_at_its_declared_costs() -> Checked {
	collective(
		"preparation_admits_the_initial_recipe_at_its_declared_costs",
		|env| {
			let idle = env.view().allocated_bytes();
			let row_work = TemporalHistoryRecipe::new(
				&Still {
					dimension: COORDINATES,
				},
				&temporal_grid()?,
				HistoryStreamLimits::default(),
			)?
			.resources()
			.maximum_work_per_row;
			// Six rows pad to eight, which the ranks share equally: rank zero has the most rows.
			let calls = ROWS.min(8 / ranks(env)?);
			let declared = QueryCosts {
				retained_bytes: 3000,
				query_bytes: 500,
				query_work: 70,
			};
			let work = calls * (row_work + 70);
			let bytes = smallest_admitted(|max_local_bytes| {
				prepare(
					env,
					&TestRecipe::new(COORDINATES, zero),
					DistributedHistoryLimits {
						max_local_bytes,
						..quick()
					},
				)
				.is_ok()
			}) + 3500;
			for (max_rhs_query_work, max_local_bytes, admitted) in [
				(work - 1, bytes, false),
				(work, bytes - 1, false),
				(work, bytes, true),
			] {
				let initial = TestRecipe::new(COORDINATES, zero).costing(declared);
				let outcome = prepare(
					env,
					&initial,
					DistributedHistoryLimits {
						max_local_bytes,
						max_rhs_query_work,
						..quick()
					},
				);
				if admitted {
					let DistributedHistoryOutcome::ZeroRhs {
						initial_identity, ..
					} = outcome?
					else {
						return Err("a zero recipe prepared an inverse".into());
					};
					assert_eq!(initial_identity, initial.identity());
				} else {
					assert!(outcome.is_err());
					assert_eq!(initial.queries(), 0);
				}
				assert_eq!(env.view().allocated_bytes(), idle);
			}
			Ok(())
		},
	)
}

#[test]
fn preparation_rejects_a_foreign_initial_recipe_before_any_query() -> Checked {
	collective(
		"preparation_rejects_a_foreign_initial_recipe_before_any_query",
		|env| {
			// The whole history's dimension is as wrong as any other.
			for dimension in [COORDINATES - 1, COORDINATES + 1, ROWS] {
				let initial = TestRecipe::new(dimension, zero);
				assert!(prepare(env, &initial, quick()).is_err());
				assert_eq!(initial.queries(), 0);
			}
			if env.size() > 1 {
				let mut initial = TestRecipe::new(COORDINATES, zero);
				initial.label = env.rank().try_into()?;
				assert!(matches!(
					prepare(env, &initial, quick()),
					Err(CfdError::Rejected(_))
				));
				assert_eq!(initial.queries(), 0);
				let own = [Complex64::new(if env.rank() == 0 { 1. } else { 2. }, 0.); COORDINATES];
				assert!(matches!(
					prepare(env, &StoredAmplitudes::new(&own), quick()),
					Err(CfdError::Rejected(_))
				));
			}
			Ok(())
		},
	)
}

/// History amplitude `j` is `(j + 1) / 10`, at the even index `2 j` of the whole register.
fn ramp(start: usize, local: usize) -> Result<Vec<Complex64>, CfdError> {
	(start..start + local)
		.map(|index| {
			let row = u32::try_from(index / 2)
				.map_err(|_| CfdError::InvalidInput("test register index"))?;
			Ok(Complex64::new(
				if index.is_multiple_of(2) && index / 2 < ROWS {
					f64::from(row + 1) / 10.
				} else {
					0.
				},
				0.,
			))
		})
		.collect()
}

#[test]
fn a_linear_readout_queries_the_kept_node_at_its_own_coordinates() -> Checked {
	collective(
		"a_linear_readout_queries_the_kept_node_at_its_own_coordinates",
		|env| {
			let inverse = prepared(env, quick())?;
			let mut state = env.state_vector_local(inverse.qubit_count())?;
			let local = state.deployment().local_amplitudes();
			let start = state.deployment().rank() * local;
			state.write_local_amplitudes(0, &ramp(start, local)?)?;
			let scale = inverse.report().physical_rescaling;
			let weights =
				TestObservable::new(
					COORDINATES,
					DiagonalRange::new(2., 4.)?,
					|index| match index {
						0 => Ok(Some(2.)),
						1 => Ok(None),
						2 => Ok(Some(4.)),
						_ => Err(CfdError::InvalidInput(
							"history index passed to an observable",
						)),
					},
				);
			let last = HistoryProjection::TemporalNode(inverse.layout().final_node());
			// 2 × 0.4 + 4 × 0.6 at the last node, and 2 × 0.1 + 4 × 0.3 more at the first.
			let kept = inverse.reduce_observable(&state, last, &weights)?;
			assert_eq!(kept.observable_identity, weights.identity());
			assert!((kept.selected_probability - (0.16 + 0.36)).abs() < 1e-13);
			assert!((kept.physical_linear_observable - scale * 3.2).norm() < 1e-13 * scale);
			let every = inverse.reduce_observable(
				&state,
				HistoryProjection::CoefficientProjection,
				&weights,
			)?;
			assert!((every.selected_probability - (0.01 + 0.09 + 0.16 + 0.36)).abs() < 1e-13);
			assert!((every.physical_linear_observable - scale * 4.6).norm() < 1e-13 * scale);
			let mass = inverse.reduce_observable(
				&state,
				last,
				&ConstantObservable::new(COORDINATES, 1.)?,
			)?;
			assert!((mass.selected_probability - (0.16 + 0.25 + 0.36)).abs() < 1e-13);
			Ok(())
		},
	)
}

#[test]
fn a_linear_readout_admits_each_observable_at_its_declared_costs() -> Checked {
	collective(
		"a_linear_readout_admits_each_observable_at_its_declared_costs",
		|env| {
			let range = DiagonalRange::new(0., 1.)?;
			let unlimited = prepared(env, quick())?;
			let local = env
				.state_vector_local(unlimited.qubit_count())?
				.deployment()
				.local_amplitudes();
			drop(unlimited);
			let limits = DistributedHistoryLimits {
				max_readout_work: local * (16 + 17),
				..quick()
			};
			let max_local_bytes = limits.max_local_bytes;
			let chunk = limits.readout_chunk_amplitudes.min(local);
			let inverse = prepared(env, limits)?;
			let state = env.state_vector_local(inverse.qubit_count())?;
			let room = max_local_bytes
				- NATIVE_BYTES
				- inverse.report().managed_external_retained_bytes
				- 32 * chunk;
			let live = env.view().allocated_bytes();
			for (retained_bytes, query_bytes, query_work, admitted) in [
				(0, 0, 18, false),
				(room - 99, 100, 17, false),
				(room - 100, 101, 17, false),
				(room - 100, 100, 17, true),
			] {
				let observable =
					TestObservable::new(COORDINATES, range, half).costing(QueryCosts {
						retained_bytes,
						query_bytes,
						query_work,
					});
				let reduced = inverse.reduce_observable(
					&state,
					HistoryProjection::CoefficientProjection,
					&observable,
				);
				assert_eq!(reduced.is_ok(), admitted);
				if !admitted {
					assert_eq!(observable.queries(), 0);
				}
				assert_eq!(env.view().allocated_bytes(), live);
			}
			Ok(())
		},
	)
}

#[test]
fn a_linear_readout_rejects_foreign_and_misbehaving_observables() -> Checked {
	collective(
		"a_linear_readout_rejects_foreign_and_misbehaving_observables",
		|env| {
			let range = DiagonalRange::new(0., 1.)?;
			let every = HistoryProjection::CoefficientProjection;
			let inverse = prepared(env, quick())?;
			let state = env.state_vector_local(inverse.qubit_count())?;
			for dimension in [COORDINATES - 1, COORDINATES + 1, ROWS] {
				let observable = TestObservable::new(dimension, range, half);
				assert!(
					inverse
						.reduce_observable(&state, every, &observable)
						.is_err()
				);
				assert_eq!(observable.queries(), 0);
			}
			let mut unordered = TestObservable::new(COORDINATES, range, half);
			unordered.selection_work = FREE.query_work + 1;
			assert!(
				inverse
					.reduce_observable(&state, every, &unordered)
					.is_err()
			);
			assert_eq!(unordered.queries(), 0);
			let observable = TestObservable::new(COORDINATES, range, half);
			let foreign =
				layout(COORDINATES, &TemporalGrid::new(0.2, 1, TemporalOrder::Dg1)?)?.final_node();
			assert!(
				inverse
					.reduce_observable(
						&state,
						HistoryProjection::TemporalNode(foreign),
						&observable
					)
					.is_err()
			);
			assert_eq!(observable.queries(), 0);
			if env.size() > 1 {
				assert!(matches!(
					inverse.reduce_observable(
						&state,
						every,
						&BasisIndicator::new(COORDINATES, rank(env)?)?
					),
					Err(CfdError::Rejected(_))
				));
				let mut observable = TestObservable::new(COORDINATES, range, half);
				observable.label = env.rank().try_into()?;
				assert!(
					inverse
						.reduce_observable(&state, every, &observable)
						.is_err()
				);
				assert_eq!(observable.queries(), 0);
				let node = inverse.layout().node(0, rank(env)?)?;
				let observable = TestObservable::new(COORDINATES, range, half);
				assert!(matches!(
					inverse.reduce_observable(
						&state,
						HistoryProjection::TemporalNode(node),
						&observable
					),
					Err(CfdError::Rejected(_))
				));
				assert_eq!(observable.queries(), 0);
			}
			// Only the rank that owns the logical coordinates meets each of these.
			for misbehaviour in [f64::NAN, f64::INFINITY, 1.5, -1.] {
				let observable =
					TestObservable::new(COORDINATES, range, |_| Ok(Some(misbehaviour)));
				assert!(
					inverse
						.reduce_observable(&state, every, &observable)
						.is_err()
				);
			}
			let failing = TestObservable::new(COORDINATES, range, |_| {
				Err(CfdError::InvalidInput("injected observable error"))
			});
			assert!(inverse.reduce_observable(&state, every, &failing).is_err());
			Ok(())
		},
	)
}

/// ADR-0003: no rank waits for one whose observable panicked.
#[test]
fn a_panicking_observable_aborts_the_job() -> Checked {
	const TEST: &str = "a_panicking_observable_aborts_the_job";
	if std::env::var_os(CHILD).is_none() {
		let output = child(TEST, 2)?.output()?;
		assert!(!output.status.success() && !output.status.timed_out);
		assert!(String::from_utf8_lossy(&output.stderr).contains("injected observable panic"));
		return Ok(());
	}
	in_child(|env| {
		let inverse = prepared(env, quick())?;
		let state = env.state_vector_local(inverse.qubit_count())?;
		let panicking = TestObservable::new(COORDINATES, DiagonalRange::new(0., 1.)?, |_| {
			panic!("injected observable panic")
		});
		let every = HistoryProjection::CoefficientProjection;
		// Reaching the end would make the child succeed.
		let _ = inverse.reduce_observable(&state, every, &panicking);
		Ok(())
	})
}

const fn at(projection: HistoryProjection) -> ProbabilityReadoutRequest {
	ProbabilityReadoutRequest {
		projection,
		limits: ProbabilityReadoutLimits {
			chunk_amplitudes: 7,
			max_work: 100_000_000,
			max_transport_bytes: 100_000_000,
			max_bytes: 64 * 1024 * 1024,
		},
	}
}

#[test]
fn a_probability_readout_admits_the_observable_at_its_declared_costs() -> Checked {
	collective(
		"a_probability_readout_admits_the_observable_at_its_declared_costs",
		|env| {
			let range = DiagonalRange::new(0., 1.)?;
			let inverse = prepared(env, quick())?;
			let mut state = env.state_vector_local(inverse.qubit_count())?;
			let local = state.deployment().local_amplitudes();
			let start = state.deployment().rank() * local;
			state.write_local_amplitudes(0, &ramp(start, local)?)?;
			let request = at(HistoryProjection::TemporalNode(
				inverse.layout().final_node(),
			));
			let free = inverse
				.reduce_probability_observable(
					&state,
					request,
					&TestObservable::new(COORDINATES, range, half),
				)?
				.resources;
			// Two passes, bounded by every history row, each now costing 70 instead of 1.
			let work = free.work_bound + 2 * ROWS * 69;
			let bytes = free.local_extra_bytes + 3500;
			let live = env.view().allocated_bytes();
			for (max_work, max_bytes, admitted) in [
				(work - 1, bytes, false),
				(work, bytes - 1, false),
				(work, bytes, true),
			] {
				let observable =
					TestObservable::new(COORDINATES, range, half).costing(QueryCosts {
						retained_bytes: 3000,
						query_bytes: 500,
						query_work: 70,
					});
				let observed = inverse.reduce_probability_observable(
					&state,
					ProbabilityReadoutRequest {
						limits: ProbabilityReadoutLimits {
							max_work,
							max_bytes,
							..request.limits
						},
						..request
					},
					&observable,
				);
				if admitted {
					assert_eq!(observed?.observable_identity, observable.identity());
				} else {
					assert!(observed.is_err());
					assert_eq!(observable.queries(), 0);
				}
				assert_eq!(env.view().allocated_bytes(), live);
			}
			Ok(())
		},
	)
}

#[test]
fn a_probability_readout_rejects_a_foreign_observable_before_any_query() -> Checked {
	collective(
		"a_probability_readout_rejects_a_foreign_observable_before_any_query",
		|env| {
			let range = DiagonalRange::new(0., 1.)?;
			let request = at(HistoryProjection::CoefficientProjection);
			let inverse = prepared(env, quick())?;
			let mut state = env.state_vector_local(inverse.qubit_count())?;
			state.init_zero()?;
			for dimension in [COORDINATES - 1, COORDINATES + 1, ROWS] {
				let observable = TestObservable::new(dimension, range, half);
				assert!(
					inverse
						.reduce_probability_observable(&state, request, &observable)
						.is_err()
				);
				assert_eq!(observable.queries(), 0);
			}
			if env.size() > 1 {
				assert!(matches!(
					inverse.reduce_probability_observable(
						&state,
						request,
						&BasisIndicator::new(COORDINATES, rank(env)?)?
					),
					Err(CfdError::Rejected(_))
				));
				let mut observable = TestObservable::new(COORDINATES, range, half);
				observable.label = env.rank().try_into()?;
				assert!(
					inverse
						.reduce_probability_observable(&state, request, &observable)
						.is_err()
				);
				assert_eq!(observable.queries(), 0);
			}
			Ok(())
		},
	)
}

#[test]
fn sampling_charges_attempts_for_selection_and_selected_shots_for_the_query() -> Checked {
	collective(
		"sampling_charges_attempts_for_selection_and_selected_shots_for_the_query",
		|env| {
			let inverse = prepared(env, quick())?;
			let mut observable =
				TestObservable::new(COORDINATES, DiagonalRange::new(1., 3.)?, half).costing(
					QueryCosts {
						query_work: 17,
						..FREE
					},
				);
			observable.selection_work = 5;
			let plan = plan_sampling(
				&SamplingRequest {
					absolute_error: 0.1,
					failure_probability: 0.05,
					joint_success_lower_bound: 0.1,
					success_bound_provenance: "hypothetical caller bound",
					max_selected_shots: 1_000_000,
					max_attempted_shots: 100_000_000,
					max_provenance_bytes: 4096,
					systematic_bias_bound: None,
				},
				observable.range(),
			)?;
			assert!(plan.attempted_shots > plan.selected_shots);
			let cost = inverse.sampling_cost(&plan, &observable)?;
			// Decoding one shot costs 16.
			assert_eq!(
				cost.classical_attempt_selection_work,
				plan.attempted_shots * (16 + 5)
			);
			assert_eq!(
				cost.classical_selected_sample_work,
				plan.selected_shots * 17
			);
			assert_eq!(cost.observable_identity, observable.identity());
			assert_eq!(observable.queries(), 0);
			observable.dimension = ROWS;
			assert!(inverse.sampling_cost(&plan, &observable).is_err());
			Ok(())
		},
	)
}

/// Read halfway through the only slab.
fn halfway(inverse: &PreparedHistoryInverse<'_, '_, '_>) -> Result<TemporalEncoding, CfdError> {
	TemporalEncoding::new(
		&TemporalInterpolation::new(
			inverse.layout().interpolation(0, 0.5)?,
			TemporalInterpolationLimits::default(),
		)?,
		TemporalEncodingLimits::default(),
	)
}

#[test]
fn temporal_postselection_admits_the_observable_at_its_declared_costs() -> Checked {
	collective(
		"temporal_postselection_admits_the_observable_at_its_declared_costs",
		|env| {
			let range = DiagonalRange::new(0., 1.)?;
			let inverse = prepared(env, quick())?;
			let encoding = halfway(&inverse)?;
			let mut state = env.state_vector_local(inverse.qubit_count())?;
			let local = state.deployment().local_amplitudes();
			let input = ramp(state.deployment().rank() * local, local)?;
			state.write_local_amplitudes(0, &input)?;
			let free = inverse
				.observe_temporal_postselected(
					&mut state,
					&encoding,
					&TestObservable::new(COORDINATES, range, half),
					TemporalReadoutLimits::default(),
				)?
				.resources;
			state.write_local_amplitudes(0, &input)?;
			// Two readouts of two passes each, bounded by every history row. The composition
			// and its nested readout each hold the retained payload.
			let work = free.incremental_global_work_bound + 4 * ROWS * 69;
			let bytes = free.local_extra_bytes + 2 * 3000 + 500;
			let live = env.view().allocated_bytes();
			for (max_work, max_bytes, admitted) in [
				(work - 1, bytes, false),
				(work, bytes - 1, false),
				(work, bytes, true),
			] {
				let observable =
					TestObservable::new(COORDINATES, range, half).costing(QueryCosts {
						retained_bytes: 3000,
						query_bytes: 500,
						query_work: 70,
					});
				let observed = inverse.observe_temporal_postselected(
					&mut state,
					&encoding,
					&observable,
					TemporalReadoutLimits {
						max_work,
						max_bytes,
						..Default::default()
					},
				);
				if admitted {
					assert_eq!(observed?.observable_identity, observable.identity());
				} else {
					assert!(observed.is_err());
					assert_eq!(observable.queries(), 0);
					assert_eq!(state.read_local_amplitudes(0, local)?, input);
				}
				assert_eq!(env.view().allocated_bytes(), live);
			}
			Ok(())
		},
	)
}

#[test]
fn temporal_postselection_reads_any_observable_of_the_interpolated_configuration() -> Checked {
	collective(
		"temporal_postselection_reads_any_observable_of_the_interpolated_configuration",
		|env| {
			let inverse = prepared(env, quick())?;
			let encoding = halfway(&inverse)?;
			let mut state = env.state_vector_local(inverse.qubit_count())?;
			let local = state.deployment().local_amplitudes();
			let input = ramp(state.deployment().rank() * local, local)?;
			let total = [0.01, 0.04, 0.09, 0.16, 0.25, 0.36].iter().sum::<f64>();
			let alpha = encoding.resources().normalization;
			// Halfway between (0.1, 0.2, 0.3) and (0.4, 0.5, 0.6).
			let population = [0.0625, 0.1225, 0.2025];
			let mass = population.iter().sum::<f64>();
			state.write_local_amplitudes(0, &input)?;
			let middle = inverse.observe_temporal_postselected(
				&mut state,
				&encoding,
				&BasisIndicator::new(COORDINATES, 1)?,
				TemporalReadoutLimits::default(),
			)?;
			let expectation = middle.conditional_expectation.ok_or("zero branch")?;
			assert!((expectation - population[1] / mass).abs() < 1e-12);
			assert!(
				(middle.joint_temporal_success_probability - mass / (alpha * alpha * total)).abs()
					< 1e-12
			);
			// An unselected coordinate is one more way for an attempt to fail.
			let later = TestObservable::new(COORDINATES, DiagonalRange::new(0., 1.)?, |index| {
				Ok(match index {
					0 => None,
					1 => Some(1.),
					_ => Some(0.),
				})
			});
			state.write_local_amplitudes(0, &input)?;
			let selected = inverse.observe_temporal_postselected(
				&mut state,
				&encoding,
				&later,
				TemporalReadoutLimits::default(),
			)?;
			let kept = population[1] + population[2];
			let expectation = selected.conditional_expectation.ok_or("zero branch")?;
			assert!((expectation - population[1] / kept).abs() < 1e-12);
			assert!(
				(selected.joint_temporal_success_probability - kept / (alpha * alpha * total))
					.abs()
					< 1e-12
			);
			Ok(())
		},
	)
}

#[test]
fn temporal_postselection_rejects_a_foreign_observable_before_any_query() -> Checked {
	collective(
		"temporal_postselection_rejects_a_foreign_observable_before_any_query",
		|env| {
			let range = DiagonalRange::new(0., 1.)?;
			let inverse = prepared(env, quick())?;
			let encoding = halfway(&inverse)?;
			let mut state = env.state_vector_local(inverse.qubit_count())?;
			let local = state.deployment().local_amplitudes();
			let input = ramp(state.deployment().rank() * local, local)?;
			state.write_local_amplitudes(0, &input)?;
			for dimension in [COORDINATES - 1, COORDINATES + 1, ROWS] {
				let observable = TestObservable::new(dimension, range, half);
				assert!(
					inverse
						.observe_temporal_postselected(
							&mut state,
							&encoding,
							&observable,
							TemporalReadoutLimits::default()
						)
						.is_err()
				);
				assert_eq!(observable.queries(), 0);
			}
			if env.size() > 1 {
				assert!(matches!(
					inverse.observe_temporal_postselected(
						&mut state,
						&encoding,
						&BasisIndicator::new(COORDINATES, rank(env)?)?,
						TemporalReadoutLimits::default()
					),
					Err(CfdError::Rejected(_))
				));
				let mut observable = TestObservable::new(COORDINATES, range, half);
				observable.label = env.rank().try_into()?;
				assert!(
					inverse
						.observe_temporal_postselected(
							&mut state,
							&encoding,
							&observable,
							TemporalReadoutLimits::default()
						)
						.is_err()
				);
				assert_eq!(observable.queries(), 0);
			}
			assert_eq!(state.read_local_amplitudes(0, local)?, input);
			Ok(())
		},
	)
}
