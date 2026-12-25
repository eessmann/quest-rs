//! The matching unitary's standalone apply on a plain `Environment`, against its
//! encoding's own scalar reference.
#![cfg(feature = "qsvt")]
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::QubitCount;
use quest::qsvt::source_transform::{ExecutionLimits, PreparedSource};
use quest_qsvt::NumericalPolicy;
use support::Layout;

#[gtest]
fn a_matching_preserves_all_sectors_controls_spectators_and_adjoint() -> Result<()> {
	support::isolated(
		"a_matching_preserves_all_sectors_controls_spectators_and_adjoint",
		|environment| {
			let encoding = support::matching(0, 1.)?;
			let layout = Layout {
				count: QubitCount::new(7)?,
				targets: vec![2, 0, 4, 1, 5],
				selectors: vec![],
				response: 3,
				outer: 6,
			};
			let mut prepared = environment.prepare_matching(
				support::shard(&encoding, 0, 1)?,
				layout.count,
				layout.targets.clone(),
				ExecutionLimits::default(),
			)?;
			let mut register = environment.state_vector(layout.count)?;
			support::differential(
				&mut register,
				(layout.count, &layout.source(), layout.controls()?),
				|block, adjoint| {
					encoding.apply_reference(block, adjoint, NumericalPolicy::default())
				},
				|| environment.allocated_bytes(),
				|register, adjoint, controls| prepared.apply(register, adjoint, controls),
				|applied| {
					verify_that!(applied.telemetry.source_queries, eq(0))?;
					verify_that!(applied.telemetry.child_events, eq(1))
				},
			)
		},
	)
}

#[gtest]
fn a_matching_rejects_targets_it_cannot_use_and_releases_its_shard() -> Result<()> {
	support::isolated(
		"a_matching_rejects_targets_it_cannot_use_and_releases_its_shard",
		|environment| {
			let encoding = support::matching(0, 1.)?;
			let before = environment.allocated_bytes();
			for targets in [vec![2, 0, 4, 1], vec![2, 0, 4, 1, 2], vec![2, 0, 4, 1, 7]] {
				let rejected = environment.prepare_matching(
					support::shard(&encoding, 0, 1)?,
					QubitCount::new(7)?,
					targets,
					ExecutionLimits::default(),
				);
				verify_that!(rejected.is_err(), eq(true))?;
				verify_that!(environment.allocated_bytes(), eq(before))?;
			}
			Ok(())
		},
	)
}
