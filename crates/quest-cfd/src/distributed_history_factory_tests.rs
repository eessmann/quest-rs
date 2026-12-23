//! Private source factory's coherent-RHS/collective transaction boundary.
#![allow(
	clippy::panic_in_result_fn,
	reason = "Bounded independent collective assertions and child exit checks"
)]
use super::*;
use crate::{
	coordinate_values::StoredAmplitudes,
	temporal_layout::{TemporalGrid, TemporalOrder},
};
use quest::collective::MpiRuntime;
use std::cell::Cell;
#[path = "../tests/support/mod.rs"]
mod support;
use support::{Still, TestRecipe};

fn launch(test: &str) -> Result<bool, Box<dyn std::error::Error>> {
	if std::env::var_os("QUEST_CFD_FACTORY_CHILD").is_some() {
		return Ok(false);
	}
	for ranks in [1, 2] {
		let status = quest_test_support::mpi::MpiTest::new(
			usize::try_from(ranks)?,
			std::time::Duration::from_secs(90),
		)?
		.args(["--exact", test, "--nocapture", "--test-threads=1"])
		.env("QUEST_CFD_FACTORY_CHILD", "1")
		.status()?;
		assert!(status.success(), "factory test MPI {ranks} failed");
	}
	Ok(true)
}

fn spectrum() -> Result<SpectralBounds, CfdError> {
	Ok(SpectralBounds::new(
		0.5,
		1.,
		SpectralEvidence::CallerPremise {
			description: "factory boundary only, spectral synthesis is not reached".into(),
		},
	)?)
}

#[test]
fn zero_rhs_skips_factory() -> Result<(), Box<dyn std::error::Error>> {
	if launch("distributed_history::factory_tests::zero_rhs_skips_factory")? {
		return Ok(());
	}
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(comm.size())?;
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(quest::MemoryBudget::new(16 * 1024 * 1024))
		.build()?;
	let recipe = TemporalHistoryRecipe::new(
		&Still { dimension: 3 },
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		crate::stream_history::HistoryStreamLimits::default(),
	)?;
	let before = env.view().allocated_bytes();
	let invoked = Cell::new(false);
	let outcome = prepare_history_inverse_from_factory(
		&env,
		&recipe,
		&StoredAmplitudes::new(&[Complex64::new(0., 0.); 3]),
		&spectrum()?,
		DistributedHistoryLimits::default(),
		|_| -> Result<
			std::iter::Empty<quest_numerics::Result<quest_numerics::sparse_stream::SparseEntry>>,
			CfdError,
		> {
			invoked.set(true);
			Err(CfdError::InvalidInput("zero RHS invoked construction"))
		},
	)?;
	assert!(matches!(outcome, DistributedHistoryOutcome::ZeroRhs { .. }));
	assert!(!invoked.get());
	drop(outcome);
	assert_eq!(env.view().allocated_bytes(), before);
	Ok(())
}

#[test]
fn one_rank_factory_failure_rejects_collectively() -> Result<(), Box<dyn std::error::Error>> {
	if launch("distributed_history::factory_tests::one_rank_factory_failure_rejects_collectively")?
	{
		return Ok(());
	}
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(comm.size())?;
	let env = CollectiveEnvironment::builder(&comm)
		.memory_budget(quest::MemoryBudget::new(16 * 1024 * 1024))
		.build()?;
	let recipe = TemporalHistoryRecipe::new(
		&Still { dimension: 3 },
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		crate::stream_history::HistoryStreamLimits::default(),
	)?;
	let before = env.view().allocated_bytes();
	let invoked = Cell::new(false);
	let initial = TestRecipe::new(3, |_| Ok(Complex64::new(1., 0.)));
	let outcome = prepare_history_inverse_from_factory(
		&env,
		&recipe,
		&initial,
		&spectrum()?,
		DistributedHistoryLimits::default(),
		|range| {
			invoked.set(true);
			let mut queried = [u8::from(initial.queries() > 0)];
			// Test-side reference over application messages, outside any step.
			let view = env.messages();
			if env.rank() == 0 {
				for peer in 1..env.size() {
					view.send(&queried, peer, 32_003).map_err(native)?;
				}
			} else {
				view.receive(&mut queried, 0, 32_003).map_err(native)?;
			}
			assert_eq!(queried, [1], "factory ran before coherent RHS");
			assert!(range.end <= recipe.dimension());
			if comm.size() > 0 {
				Err(CfdError::InvalidInput("every owner's spool failure"))
			} else {
				Ok(std::iter::empty::<
					quest_numerics::Result<quest_numerics::sparse_stream::SparseEntry>,
				>())
			}
		},
	);
	assert!(outcome.is_err(), "one-rank factory failure was not agreed");
	assert!(invoked.get());
	drop(outcome);
	assert_eq!(env.view().allocated_bytes(), before);
	Ok(())
}
