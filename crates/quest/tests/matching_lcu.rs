//! The weighted sum's standalone apply on a plain `Environment`, against its portable
//! gate stream.
#![cfg(feature = "qsvt")]
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::qsvt::{
	matching_lcu::{MatchingLcuLimits, PreparedMatchingLcu},
	source_transform::{ExecutionLimits, PreparedSource},
};
use quest::{Complex64, Environment};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::MatchingEncoding;
use quest_qsvt::replay::ReplayEncoding;

fn prepare<'env>(
	environment: &'env Environment,
	terms: &[(Complex64, MatchingEncoding)],
	selectors: Vec<usize>,
	limits: MatchingLcuLimits,
) -> Result<quest::qsvt::Result<PreparedMatchingLcu<'env, Environment>>> {
	let layout = support::weighted_layout()?;
	let children = terms
		.iter()
		.map(|(weight, encoding)| {
			let child = environment.prepare_matching(
				support::shard(encoding, 0, 1)?,
				layout.count,
				layout.targets.clone(),
				ExecutionLimits::default(),
			)?;
			Ok((*weight, child))
		})
		.collect::<Result<Vec<_>>>()?;
	Ok(environment.prepare_matching_lcu(children, selectors, limits))
}

#[gtest]
fn a_weighted_sum_is_its_portable_unitary_on_the_whole_register() -> Result<()> {
	support::isolated(
		"a_weighted_sum_is_its_portable_unitary_on_the_whole_register",
		|environment| {
			for edge in [false, true] {
				let layout = support::weighted_layout()?;
				let terms = support::terms(edge)?;
				let mut prepared = prepare(
					environment,
					&terms,
					layout.selectors.clone(),
					MatchingLcuLimits::default(),
				)??;
				let survivors: &[usize] = if edge { &[0, 2, 3, 4] } else { &[0, 1, 2] };
				verify_that!(prepared.plan().surviving_indices(), eq(survivors))?;
				let portable = support::weighted_sum(terms)?;
				let mut register = environment.state_vector(layout.count)?;
				support::differential(
					&mut register,
					(layout.count, &layout.source(), layout.controls()?),
					|block, adjoint| {
						portable.apply_reference(block, adjoint, NumericalPolicy::default())
					},
					|| environment.allocated_bytes(),
					|register, adjoint, controls| prepared.apply(register, adjoint, controls),
					|applied| {
						verify_that!(applied.telemetry.source_queries, eq(0))?;
						verify_that!(applied.telemetry.child_events, eq(survivors.len()))
					},
				)?;
			}
			Ok(())
		},
	)
}

/// A rejection drops the children it consumed, after its step has closed.
#[gtest]
fn a_rejected_weighted_sum_gives_back_its_children() -> Result<()> {
	support::isolated(
		"a_rejected_weighted_sum_gives_back_its_children",
		|environment| {
			let terms = support::terms(false)?;
			let selectors = support::weighted_layout()?.selectors;
			let limits = MatchingLcuLimits::default();
			let mut few = limits;
			few.plan.max_terms = 2;
			let mut small = limits;
			small.plan.max_bytes = 1;
			let before = environment.allocated_bytes();
			for (name, terms, selectors, limits) in [
				("no terms", &[][..], vec![], limits),
				("one selector too few", &terms, vec![8], limits),
				("a selector on a target", &terms, vec![8, 0], limits),
				("a selector off the register", &terms, vec![8, 9], limits),
				("far too many selectors", &terms, vec![3; 1 << 18], limits),
				("too many terms", &terms, selectors.clone(), few),
				("a plan over its ceiling", &terms, selectors, small),
			] {
				let rejected = prepare(environment, terms, selectors, limits)?;
				verify_that!(rejected.is_err(), eq(true))
					.with_failure_message(|| name.to_owned())?;
				verify_that!(environment.allocated_bytes(), eq(before))?;
			}
			Ok(())
		},
	)
}
