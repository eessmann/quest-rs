//! The weighted sum's standalone apply over MPI, from shards produced where their
//! entries are, against its portable gate stream. The body under test is the CPU's.
#![cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
#![allow(
	clippy::arithmetic_side_effects,
	reason = "registers of at most 512 amplitudes over at most eight ranks"
)]
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::MemoryBudget;
use quest::collective::{CollectiveEnvironment, MpiCommunicator, NodePlacement};
use quest::qsvt::{
	matching::preprocess::{ProducerLimits, produce_matching},
	matching_lcu::MatchingLcuLimits,
	source_transform::{ExecutionLimits, PreparedSource},
};
use quest_numerics::sparse_stream::SparseEntry;
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::MatchingShard;
use quest_qsvt::replay::ReplayEncoding;

#[gtest]
fn a_weighted_sum_is_its_portable_unitary_across_ranks() -> Result<()> {
	support::on_ranks(
		"a_weighted_sum_is_its_portable_unitary_across_ranks",
		&[1, 2, 4, 8],
		compare,
	)
}
#[gtest]
fn a_weighted_sum_is_its_portable_unitary_on_a_split_communicator() -> Result<()> {
	support::on_ranks(
		"a_weighted_sum_is_its_portable_unitary_on_a_split_communicator",
		&[4],
		|world| compare(&world.split_power_of_two(2)?),
	)
}

/// This rank's shard, from the entries that originate here: no rank holds the source.
fn produce(comm: &MpiCommunicator<'_>, ordinal: u32, scale: f64) -> Result<MatchingShard> {
	let (rank, ranks) = (usize::try_from(comm.rank())?, usize::try_from(comm.size())?);
	let entries = support::entries(ordinal, scale)
		.into_iter()
		.zip(0_u64..)
		.enumerate()
		.filter(|(index, _)| index % ranks == rank)
		.map(|(_, ((row, column, value), ordinal))| {
			Ok(SparseEntry {
				row,
				column,
				ordinal,
				value,
			})
		});
	let produced = produce_matching(comm, 2, 3, entries, ProducerLimits::default())?;
	Ok(produced.into_parts().0)
}
fn compare(comm: &MpiCommunicator<'_>) -> Result<()> {
	let budget = MemoryBudget::new(64 << 20);
	let environment = CollectiveEnvironment::builder(comm)
		.memory_budget(budget)
		.node_placement(NodePlacement {
			ranks_per_node: usize::try_from(comm.size())?,
			node_budget: budget,
		})
		.build()?;
	let layout = support::weighted_layout()?;
	let mut limits = MatchingLcuLimits::default();
	limits.plan.max_bytes = 1 << 20;
	for edge in [false, true] {
		let children = support::weights(edge)
			.into_iter()
			.map(|(weight, ordinal, scale)| {
				let child = environment.prepare_matching(
					produce(comm, ordinal, scale)?,
					layout.count,
					layout.targets.clone(),
					ExecutionLimits::default(),
				)?;
				Ok((weight, child))
			})
			.collect::<Result<Vec<_>>>()?;
		let mut prepared =
			environment.prepare_matching_lcu(children, layout.selectors.clone(), limits)?;
		let survivors: &[usize] = if edge { &[0, 2, 3, 4] } else { &[0, 1, 2] };
		verify_that!(prepared.plan().surviving_indices(), eq(survivors))?;
		let portable = support::weighted_sum(support::terms(edge)?)?;
		let mut register = environment.state_vector_local(layout.count)?;
		support::differential(
			&mut register,
			(layout.count, &layout.source(), layout.controls()?),
			|block, adjoint| portable.apply_reference(block, adjoint, NumericalPolicy::default()),
			|| environment.view().allocated_bytes(),
			|register, adjoint, controls| prepared.apply(register, adjoint, controls),
			|applied| {
				verify_that!(applied.telemetry.exact, eq(true))?;
				verify_that!(applied.telemetry.child_events, eq(survivors.len()))
			},
		)?;
	}
	Ok(())
}
