//! The matching's envelope model, on shapes whose protocol rounds are counted by hand.
#![cfg(feature = "qsvt")]
#![allow(
	clippy::arithmetic_side_effects,
	reason = "hand-counted envelopes of a nine-qubit register over at most eight ranks"
)]
use googletest::prelude::*;
use quest::qsvt::matching::MatchingExecutionCost;

const SHAPE: MatchingExecutionCost = MatchingExecutionCost {
	width: 9,
	ranks: 1,
	flag: 1,
	color_qubits: 2,
	records: 17,
};

/// Every round visits at most 64 pairs; a rank sends each peer four packets a round, of
/// at most 5128 bytes.
#[gtest]
fn an_envelope_covers_every_protocol_round_and_peer() -> Result<()> {
	for (ranks, flag, rounds, rank_bytes) in [
		// 512 amplitudes on one rank make 256 pairs, and nothing travels.
		(1, 1, 4, 0),
		// Two ranks hold 128 pairs each.
		(2, 32, 4, 4 * 4 * 5128),
		// The flag is the rank bit: one rank owns all 256 pairs.
		(2, 256, 4, 4 * 4 * 5128),
		(4, 1, 4, 4 * 4 * 3 * 5128),
		// Eight ranks still take a round each for 32 pairs.
		(8, 1, 8, 4 * 8 * 7 * 5128),
		// Half of eight ranks own 64 pairs each.
		(8, 256, 4, 4 * 4 * 7 * 5128),
	] {
		let envelope = MatchingExecutionCost {
			ranks,
			flag,
			..SHAPE
		}
		.admit()?;
		expect_that!(envelope.rank_application_bytes, eq(rank_bytes));
		expect_that!(envelope.aggregate_application_bytes, eq(ranks * rank_bytes));
		// Two copies, a Hadamard before and after per color, a read and a write a round.
		expect_that!(envelope.native_dispatches, eq(6 + 2 * rounds));
		expect_that!(envelope.rank_work, gt(0));
		expect_that!(envelope.aggregate_work, eq(ranks * envelope.rank_work));
		expect_that!(envelope.live_peak_bytes, eq(0));
	}
	Ok(())
}

#[gtest]
fn an_impossible_shape_or_an_overflow_is_rejected() {
	for (ranks, flag) in [(3, 1), (2, 0), (2, 512), (1024, 1)] {
		let shape = MatchingExecutionCost {
			ranks,
			flag,
			..SHAPE
		};
		expect_true!(shape.admit().is_err(), "{shape:?}");
	}
	for (width, records) in [(60, usize::MAX), (64, 17), (9, usize::MAX)] {
		let shape = MatchingExecutionCost {
			width,
			records,
			..SHAPE
		};
		expect_true!(shape.admit().is_err(), "{shape:?}");
	}
}
