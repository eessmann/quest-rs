//! The replay gate executor over MPI: what distribution adds to `replay_gates`.
#![cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
#![allow(
	clippy::arithmetic_side_effects,
	reason = "differences of small sequence numbers"
)]
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::collective::CollectiveEnvironment;
use quest::qsvt::replay_native::ReplayGateExecutor;
use quest::{Complex64, QubitCount};
use quest_qsvt::replay::{ReplayGate, ReplayKind};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};
use support::Amplitudes;

const fn gate(kind: ReplayKind, target: Option<usize>, mask: usize, value: usize) -> ReplayGate {
	ReplayGate {
		kind,
		target,
		control_mask: mask,
		control_value: value,
	}
}

/// The controlling qubit is in every rank prefix, so both gates cross ranks.
#[gtest]
fn a_replay_of_many_gates_is_one_step_across_ranks() -> Result<()> {
	support::on_ranks(
		"a_replay_of_many_gates_is_one_step_across_ranks",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let count = QubitCount::new(3)?;
			let mut register = environment.state_vector_local(count)?;
			let mut executor = ReplayGateExecutor::new(&environment, count)?;
			register.init_zero()?;
			let before = support::next_sequence(&environment)?;
			executor.replay(&mut register, |visit| {
				visit(gate(ReplayKind::H, Some(2), 0, 0))?;
				visit(gate(ReplayKind::X, Some(0), 0b100, 0b100))?;
				visit(gate(ReplayKind::Phase(FRAC_PI_2), None, 0b101, 0b101))
			})?;
			verify_that!(support::next_sequence(&environment)? - before, eq(2))?;
			let mut expected = [Complex64::new(0., 0.); 8];
			expected[0b000] = Complex64::new(FRAC_1_SQRT_2, 0.);
			expected[0b101] = Complex64::new(0., FRAC_1_SQRT_2);
			verify_that!(register.holds(&expected, 1e-15)?, eq(true))
		},
	)
}

/// One amplitude per rank holds a diagonal phase, but no gate that mixes two amplitudes:
/// neither a dense gate nor the X gates around a negative phase control.
#[gtest]
fn a_dense_gate_needs_two_local_amplitudes_on_every_rank() -> Result<()> {
	support::on_ranks(
		"a_dense_gate_needs_two_local_amplitudes_on_every_rank",
		&[2],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let count = QubitCount::new(1)?;
			let mut register = environment.state_vector_local(count)?;
			let mut executor = ReplayGateExecutor::new(&environment, count)?;
			register.init_plus()?;
			let phase = ReplayKind::Phase(FRAC_PI_2);
			for dense in [
				gate(ReplayKind::H, Some(0), 0, 0),
				gate(ReplayKind::X, Some(0), 0, 0),
				gate(ReplayKind::Ry(0.3), Some(0), 0, 0),
				gate(phase, None, 1, 0),
			] {
				support::rejection(
					&mut register,
					|| environment.view().allocated_bytes(),
					|register| {
						executor.replay(register, |visit| {
							visit(gate(phase, None, 1, 1))?;
							visit(dense)
						})
					},
				)?;
			}
			executor.replay(&mut register, |visit| visit(gate(phase, None, 1, 1)))?;
			let expected = [
				Complex64::new(FRAC_1_SQRT_2, 0.),
				Complex64::new(0., FRAC_1_SQRT_2),
			];
			verify_that!(register.holds(&expected, 1e-15)?, eq(true))
		},
	)
}
