//! The execution envelope's arithmetic and its one ceiling check, as pure functions.
#![cfg(feature = "qsvt")]
#![allow(
	clippy::arithmetic_side_effects,
	reason = "one more than a fixed small ceiling"
)]
use googletest::prelude::*;
use quest::qsvt::{
	Error,
	source_transform::{Controls, ExecutionEnvelope, ExecutionLimits},
};

/// Seven distinct components, so that no two can be swapped unnoticed.
const FIRST: ExecutionEnvelope = ExecutionEnvelope {
	rank_work: 1,
	aggregate_work: 2,
	native_dispatches: 3,
	control_calls: 4,
	rank_application_bytes: 5,
	aggregate_application_bytes: 6,
	live_peak_bytes: 700,
};
const SECOND: ExecutionEnvelope = ExecutionEnvelope {
	rank_work: 10,
	aggregate_work: 20,
	native_dispatches: 30,
	control_calls: 40,
	rank_application_bytes: 50,
	aggregate_application_bytes: 60,
	live_peak_bytes: 70,
};
type Component = fn(&mut ExecutionEnvelope) -> &mut usize;
const COMPONENTS: [(&str, Component); 7] = [
	("rank work", |e| &mut e.rank_work),
	("aggregate work", |e| &mut e.aggregate_work),
	("native dispatches", |e| &mut e.native_dispatches),
	("control calls", |e| &mut e.control_calls),
	("rank application bytes", |e| &mut e.rank_application_bytes),
	("aggregate application bytes", |e| {
		&mut e.aggregate_application_bytes
	}),
	("live peak bytes", |e| &mut e.live_peak_bytes),
];

#[gtest]
fn flows_add_and_the_live_peak_is_a_maximum() -> googletest::Result<()> {
	let expected = ExecutionEnvelope {
		rank_work: 11,
		aggregate_work: 22,
		native_dispatches: 33,
		control_calls: 44,
		rank_application_bytes: 55,
		aggregate_application_bytes: 66,
		live_peak_bytes: 700,
	};
	expect_that!(FIRST.then(SECOND)?, eq(expected));
	expect_that!(SECOND.then(FIRST)?, eq(expected));
	expect_that!(ExecutionEnvelope::default().then(FIRST)?, eq(FIRST));
	Ok(())
}

#[gtest]
fn composition_is_associative() -> googletest::Result<()> {
	let third = ExecutionEnvelope {
		native_dispatches: 7,
		live_peak_bytes: 900,
		..FIRST
	};
	expect_that!(
		FIRST.then(SECOND)?.then(third)?,
		eq(FIRST.then(SECOND.then(third)?)?)
	);
	Ok(())
}

#[gtest]
fn overflow_of_any_flow_is_an_error() -> googletest::Result<()> {
	for (name, component) in COMPONENTS {
		let mut full = ExecutionEnvelope::default();
		*component(&mut full) = usize::MAX;
		let composed = full.then(FIRST);
		if name == "live peak bytes" {
			expect_that!(composed?.live_peak_bytes, eq(usize::MAX));
		} else {
			expect_true!(
				matches!(composed, Err(Error::Runtime(quest::Error::Overflow))),
				"{name}"
			);
		}
	}
	Ok(())
}

#[gtest]
fn the_ceiling_is_checked_component_by_component() -> googletest::Result<()> {
	expect_that!(
		ExecutionLimits { ceiling: FIRST }.admit(FIRST)?,
		eq(FIRST),
		"a ceiling admits what reaches it"
	);
	for (name, component) in COMPONENTS {
		let mut required = FIRST;
		*component(&mut required) += 1;
		let Err(Error::Ceiling {
			component: rejected,
			required: over,
			ceiling,
		}) = ExecutionLimits { ceiling: FIRST }.admit(required)
		else {
			return fail!("{name} exceeded its ceiling and was admitted");
		};
		expect_that!(rejected, eq(name));
		expect_that!(over, eq(ceiling + 1));
	}
	Ok(())
}

#[gtest]
fn limits_are_uncapped_by_default() -> googletest::Result<()> {
	let mut largest = ExecutionEnvelope::default();
	for (_, component) in COMPONENTS {
		*component(&mut largest) = usize::MAX;
	}
	expect_that!(ExecutionLimits::default().admit(largest)?, eq(largest));
	Ok(())
}

#[gtest]
fn a_control_value_lies_within_its_mask() -> googletest::Result<()> {
	let controls = Controls::new(0b101, 0b100)?;
	expect_that!((controls.mask(), controls.value()), eq((0b101, 0b100)));
	expect_that!(Controls::new(0, 0)?, eq(Controls::NONE));
	expect_true!(Controls::new(0b101, 0b010).is_err());
	Ok(())
}
