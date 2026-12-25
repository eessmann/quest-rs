#![cfg(feature = "distributed")]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	clippy::too_many_lines,
	clippy::suboptimal_flops,
	clippy::items_after_statements,
	reason = "Bounded independent stored history and complete small native partition checks"
)]
use quest::collective::{CollectiveEnvironment, MpiRuntime};
#[path = "../../../runtime/quest/examples/support/mpi.rs"]
mod mpi_support;
mod support;
use quest_cfd::{
	CfdError,
	histories::classical_history::{ReferenceBudget, solve_reference},
	histories::distributed_history::{
		DistributedHistoryLimits, DistributedHistoryOutcome, prepare_history_inverse,
	},
	histories::history::{HistoryDynamics, HistorySystem},
	histories::stream_history::{HistoryRowDynamics, HistoryStreamLimits, TemporalHistoryRecipe},
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	readout::coordinate_values::{ConstantObservable, StoredAmplitudes},
	readout::probability_observation::{DiagonalRange, HistoryProjection},
};
use quest_numerics::{Complex64, SparseLimits};
use support::{TestObservable, TestRecipe};
struct Dynamics;
impl HistoryRowDynamics for Dynamics {
	fn dimension(&self) -> usize {
		3
	}
	fn max_row_entries(&self) -> usize {
		2
	}
	fn retained_bytes(&self) -> Result<usize, CfdError> {
		Ok(0)
	}
	fn row_query_bytes(&self) -> usize {
		0
	}
	fn row_query_work(&self) -> usize {
		8
	}
	fn visit_row(
		&self,
		t: f64,
		r: usize,
		v: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		v(r, Complex64::new(-0.2 - t, 0.3))?;
		if r == 0 {
			v(1, Complex64::new(0.1, 0.2))?;
		}
		Ok(())
	}
	fn source_entry(&self, t: f64, r: usize) -> Result<Complex64, CfdError> {
		Ok(Complex64::new(
			t,
			-t * f64::from(u32::try_from(r).map_err(|_| CfdError::InvalidInput("test index"))?),
		))
	}
}
impl HistoryDynamics for Dynamics {
	fn dimension(&self) -> usize {
		3
	}
	fn max_generator_entries(&self) -> usize {
		6
	}
	fn retained_bytes(&self) -> Result<usize, CfdError> {
		Ok(0)
	}
	fn visit_generator(
		&self,
		t: f64,
		v: &mut dyn FnMut(usize, usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		for r in 0..3 {
			self.visit_row(t, r, &mut |c, x| v(r, c, x))?;
		}
		Ok(())
	}
	fn visit_source(
		&self,
		t: f64,
		v: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		for r in 0..3 {
			v(r, self.source_entry(t, r)?)?;
		}
		Ok(())
	}
}
#[test]
fn streamed_inverse_preserves_physical_scaling_and_whole_native_register()
-> Result<(), Box<dyn std::error::Error>> {
	if std::env::var_os("QUEST_CFD_MPI_CHILD").is_none() {
		for (ranks, split) in [(1, 0), (2, 0), (4, 0), (8, 0), (4, 1)] {
			let status = quest_test_support::mpi::MpiTest::new(
				usize::try_from(ranks)?,
				std::time::Duration::from_secs(180),
			)?
			.args([
				"--exact",
				"streamed_inverse_preserves_physical_scaling_and_whole_native_register",
				"--nocapture",
				"--test-threads=1",
			])
			.env("QUEST_CFD_MPI_CHILD", "1")
			.env("QUEST_CFD_MPI_SPLIT", split.to_string())
			.status()?;
			assert!(status.success(), "MPI {ranks} split={split} failed");
		}
		return Ok(());
	}
	let runtime = MpiRuntime::initialize()?;
	let world = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(world.size())?;
	let split = std::env::var("QUEST_CFD_MPI_SPLIT").as_deref() == Ok("1");
	let comm = if split {
		world.split_power_of_two(2)?
	} else {
		world.duplicate()?
	};
	let group = if split { world.rank() / 2 } else { 0 };
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(quest::MemoryBudget::new(16 * 1024 * 1024))
		.build()?;
	let temporal_grid = TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?;
	let recipe =
		TemporalHistoryRecipe::new(&Dynamics, &temporal_grid, HistoryStreamLimits::default())?;
	let initial = [
		Complex64::new(0.2 + f64::from(group) * 0.1, -0.1),
		Complex64::new(0.3, 0.4),
		Complex64::new(-0.1, 0.2),
	];
	let stored = HistorySystem::assemble_dynamics(
		&Dynamics,
		&initial,
		&temporal_grid,
		SparseLimits::default(),
	)?;
	let reference = solve_reference(&stored, ReferenceBudget::default())?;
	let spectrum = stored.spectral_bounds(SparseLimits::default())?;
	let counted = TestRecipe::new(3, |i| Ok(initial[i]));
	let outcome = prepare_history_inverse(
		&env,
		&recipe,
		&counted,
		&spectrum,
		DistributedHistoryLimits {
			approximation_tolerance: 1e-3,
			..Default::default()
		},
	)?;
	let DistributedHistoryOutcome::Prepared(mut prepared) = outcome else {
		return Err("unexpected zero".into());
	};
	assert!(prepared.report().projector_response_bound.is_some());
	let parts = usize::try_from(comm.size())?;
	let rank = usize::try_from(comm.rank())?;
	assert_eq!(
		counted.queries(),
		3usize.saturating_sub(rank * (8 / parts)).min(8 / parts)
	); // the local recipe is only queried for the initial temporal block.
	let mut state = env.state_vector_local(prepared.qubit_count())?;
	prepared.initialize_rhs(&mut state)?;
	prepared.apply_inverse(&mut state, false)?;
	let reduction = prepared.reduce_observable(
		&state,
		HistoryProjection::TemporalNode(prepared.layout().node(0, 1)?),
		&ConstantObservable::new(3, 1.)?,
	)?;
	let expected: Complex64 = reference.solution[3..6].iter().copied().sum();
	assert!((reduction.physical_linear_observable - expected).norm() < 0.02);
	let expected_norm = reference.solution[3..6]
		.iter()
		.map(Complex64::norm_sqr)
		.sum::<f64>();
	assert!((reduction.physical_selected_squared_norm - expected_norm).abs() < 0.02);
	assert!(
		reduction.inverse_success_probability > 0.0 && reduction.inverse_success_probability <= 1.0
	);
	assert!((reduction.total_probability - 1.0).abs() < 1e-10);
	let report = prepared.report();
	assert!(
		(report.physical_rescaling - report.rhs_norm / (report.alpha * report.reciprocal_scale))
			.abs()
			< 1e-13
	);
	if comm.rank() == 0 {
		println!(
			"group={group} dimension={} degree={} alpha={} rhs_gates={} producer_edges={} success={} scale={} selected_mass={}",
			report.history_dimension,
			report.polynomial_degree,
			report.alpha,
			report.rhs_preparation.elementary_gates,
			report.producer.global_edges,
			reduction.inverse_success_probability,
			report.physical_rescaling,
			reduction.physical_selected_squared_norm
		);
	}
	// Every failure and padding sector contains a distinct nonzero amplitude.
	let local = state.deployment().local_amplitudes();
	let start = state.deployment().rank() * local;
	let values = (0..local)
		.map(|i| {
			let x = f64::from(u32::try_from(start + i).unwrap_or(0));
			Complex64::new((0.13 * x).sin(), (0.17 * x).cos())
		})
		.collect::<Vec<_>>();
	state.write_local_amplitudes(0, &values)?;
	for value in [0, 1] {
		prepared.prepare_rhs(&mut state, 1, value, false)?;
		prepared.prepare_rhs(&mut state, 1, value, true)?;
		for (a, b) in state.read_local_amplitudes(0, local)?.iter().zip(&values) {
			assert!((*a - *b).norm() < 2e-12);
		}
	}
	prepared.apply_inverse(&mut state, false)?;
	prepared.apply_inverse(&mut state, true)?;
	for (actual, expected) in state.read_local_amplitudes(0, local)?.iter().zip(&values) {
		assert!((*actual - *expected).norm() < 2e-10);
	}
	Ok(())
}
#[test]
fn collective_history_admission_and_zero_rhs_do_not_mutate_state()
-> Result<(), Box<dyn std::error::Error>> {
	if std::env::var_os("QUEST_CFD_MPI_ADMISSION").is_none() {
		let status = quest_test_support::mpi::MpiTest::new(4, std::time::Duration::from_secs(90))?
			.args([
				"--exact",
				"collective_history_admission_and_zero_rhs_do_not_mutate_state",
				"--nocapture",
				"--test-threads=1",
			])
			.env("QUEST_CFD_MPI_ADMISSION", "1")
			.status()?;
		assert!(status.success());
		return Ok(());
	}
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(comm.size())?;
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(quest::MemoryBudget::new(16 * 1024 * 1024))
		.build()?;
	let temporal_grid = TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?;
	let recipe =
		TemporalHistoryRecipe::new(&Dynamics, &temporal_grid, HistoryStreamLimits::default())?;
	let spectrum = quest_qsvt::reciprocal::SpectralBounds::new(
		0.5,
		1.0,
		quest_qsvt::reciprocal::SpectralEvidence::CallerPremise {
			description: "test caller spectral premise".into(),
		},
	)?;
	let ones = [Complex64::new(1., 0.); 3];
	let ones = StoredAmplitudes::new(&ones);
	let before = env.view().allocated_bytes();
	let rank_bytes = usize::try_from(comm.rank())?
		.checked_add(1)
		.and_then(|n| n.checked_mul(64))
		.ok_or("external bytes")?;
	let reservation = env.reserve_external_bytes(rank_bytes)?;
	assert_eq!(reservation.bytes(), rank_bytes);
	assert_eq!(env.view().allocated_bytes(), before + rank_bytes);
	drop(reservation);
	assert_eq!(env.view().allocated_bytes(), before);
	assert!(env.reserve_external_bytes(usize::MAX).is_err());
	assert_eq!(env.view().allocated_bytes(), before);

	for limits in [
		DistributedHistoryLimits {
			max_local_bytes: 1,
			..Default::default()
		},
		DistributedHistoryLimits {
			max_rhs_query_work: 0,
			..Default::default()
		},
		DistributedHistoryLimits {
			max_degree: 1,
			..Default::default()
		},
	] {
		assert!(prepare_history_inverse(&env, &recipe, &ones, &spectrum, limits).is_err());
		assert_eq!(env.view().allocated_bytes(), before);
	}
	assert!(
		prepare_history_inverse(
			&env,
			&recipe,
			&TestRecipe::new(3, |_| Err(CfdError::InvalidInput("injected initial error"))),
			&spectrum,
			DistributedHistoryLimits::default()
		)
		.is_err()
	);
	assert_eq!(env.view().allocated_bytes(), before);

	let (slabs, order) = if comm.rank() == 0 {
		(2, TemporalOrder::Dg2)
	} else {
		(3, TemporalOrder::Dg1)
	};
	let grid = TemporalHistoryRecipe::new(
		&Dynamics,
		&TemporalGrid::new(0.1, slabs, order)?,
		HistoryStreamLimits::default(),
	)?;
	let counted = TestRecipe::new(3, |_| Ok(1.0.into()));
	assert!(
		prepare_history_inverse(
			&env,
			&grid,
			&counted,
			&spectrum,
			DistributedHistoryLimits {
				max_degree: 1,
				..Default::default()
			}
		)
		.is_err()
	);
	let no_query = mpi_support::all(&comm, counted.queries() == 0)?;
	assert!(
		no_query,
		"different temporal grids with equal dimension must reject before RHS generation"
	);
	let limits = DistributedHistoryLimits {
		certification: None,
		approximation_tolerance: 1e-2,
		preparation: quest::qsvt::amplitude_preparation::DistributedPreparationLimits {
			max_native_dispatches: 0,
			..Default::default()
		},
		..Default::default()
	};
	let DistributedHistoryOutcome::Prepared(mut inadmissible) =
		prepare_history_inverse(&env, &recipe, &ones, &spectrum, limits)?
	else {
		return Err("unexpected zero".into());
	};
	let mut state = env.state_vector_local(inadmissible.qubit_count())?;
	state.init_plus()?;
	let original = state.read_local_amplitudes(0, state.deployment().local_amplitudes())?;
	assert!(inadmissible.initialize_rhs(&mut state).is_err());
	assert_eq!(
		state.read_local_amplitudes(0, state.deployment().local_amplitudes())?,
		original
	);
	let wrong = env.state_vector_local(quest::QubitCount::new(
		inadmissible.qubit_count().get() + 1,
	)?)?;
	let every = HistoryProjection::CoefficientProjection;
	assert!(
		inadmissible
			.reduce_observable(&wrong, every, &ConstantObservable::new(3, 1.)?)
			.is_err()
	);
	assert!(
		inadmissible
			.reduce_observable(&state, every, &ConstantObservable::new(3, f64::MAX / 2.)?)
			.is_err(),
		"scaled finite observable must reject overflow collectively"
	);
	assert!(
		inadmissible
			.reduce_observable(
				&state,
				every,
				&TestObservable::new(3, DiagonalRange::new(1., 1.)?, |_| Err(
					CfdError::InvalidInput("injected observable error")
				))
			)
			.is_err()
	);
	assert_eq!(
		state.read_local_amplitudes(0, state.deployment().local_amplitudes())?,
		original
	);
	drop(wrong);
	drop(state);
	drop(inadmissible);
	assert_eq!(env.view().allocated_bytes(), before);
	struct Zero;
	impl HistoryRowDynamics for Zero {
		fn dimension(&self) -> usize {
			4
		}
		fn max_row_entries(&self) -> usize {
			0
		}
		fn retained_bytes(&self) -> Result<usize, CfdError> {
			Ok(0)
		}
		fn row_query_bytes(&self) -> usize {
			0
		}
		fn row_query_work(&self) -> usize {
			0
		}
		fn visit_row(
			&self,
			_: f64,
			_: usize,
			_: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
		) -> Result<(), CfdError> {
			Ok(())
		}
		fn source_entry(&self, _: f64, _: usize) -> Result<Complex64, CfdError> {
			Ok(0.0.into())
		}
	}
	let zero = TemporalHistoryRecipe::new(
		&Zero,
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		HistoryStreamLimits::default(),
	)?;
	assert!(matches!(
		prepare_history_inverse(
			&env,
			&zero,
			&StoredAmplitudes::new(&[Complex64::new(0., 0.); 4]),
			&spectrum,
			DistributedHistoryLimits::default()
		)?,
		DistributedHistoryOutcome::ZeroRhs { .. }
	));
	assert_eq!(env.view().allocated_bytes(), before);
	Ok(())
}
