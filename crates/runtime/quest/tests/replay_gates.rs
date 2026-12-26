//! The replay gate executor on a plain `Environment`: what its two halves and `replay`
//! do on either context.
#![cfg(feature = "qsvt")]
#![allow(
	clippy::arithmetic_side_effects,
	reason = "differences of small sequence numbers"
)]
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::collective::{ExecutionContext, Operation};
use quest::qsvt::{
	Error,
	replay_native::{GateVisitor, ReplayGateExecutor},
};
use quest::{Complex64, QubitCount};
use quest_qsvt::replay::{ReplayGate, ReplayKind};
use std::{cell::Cell, f64::consts::FRAC_1_SQRT_2};
use support::Amplitudes;

const fn gate(kind: ReplayKind, target: usize) -> ReplayGate {
	ReplayGate {
		kind,
		target: Some(target),
		control_mask: 0,
		control_value: 0,
	}
}
const HADAMARD: ReplayGate = gate(ReplayKind::H, 0);
/// Qubit 1 flipped where qubit 0 is set.
const CONTROLLED_X: ReplayGate = ReplayGate {
	control_mask: 1,
	control_value: 1,
	..gate(ReplayKind::X, 1)
};

/// A gate list as a stream.
fn stream(gates: &[ReplayGate]) -> impl Fn(GateVisitor<'_>) -> quest_qsvt::Result<()> {
	|visit| gates.iter().try_for_each(|&gate| visit(gate))
}
fn is_state(register: &impl Amplitudes, expected: [f64; 4]) -> Result<()> {
	let expected = expected.map(|amplitude| Complex64::new(amplitude, 0.));
	verify_that!(register.holds(&expected, 1e-15)?, eq(true))
}

#[gtest]
fn a_replay_applies_its_whole_stream_in_one_step() -> Result<()> {
	support::isolated(
		"a_replay_applies_its_whole_stream_in_one_step",
		|environment| {
			let count = QubitCount::new(2)?;
			let mut register = environment.state_vector(count)?;
			let mut executor = ReplayGateExecutor::new(environment, count)?;
			register.init_zero()?;
			let bytes = environment.allocated_bytes();
			let before = support::next_sequence(environment)?;
			executor.replay(&mut register, stream(&[HADAMARD, CONTROLLED_X]))?;
			let after = support::next_sequence(environment)?;
			verify_that!(after - before, eq(2))?;
			verify_that!(environment.allocated_bytes(), eq(bytes))?;
			is_state(&register, [FRAC_1_SQRT_2, 0., 0., FRAC_1_SQRT_2])
		},
	)
}

/// The bad gate comes last, so an unchanged register shows that no gate ran.
#[gtest]
fn a_malformed_gate_is_rejected_before_any_gate_runs() -> Result<()> {
	support::isolated(
		"a_malformed_gate_is_rejected_before_any_gate_runs",
		|environment| {
			let count = QubitCount::new(2)?;
			let mut register = environment.state_vector(count)?;
			let mut executor = ReplayGateExecutor::new(environment, count)?;
			register.init_zero()?;
			for (defect, gate) in [
				("a NaN angle", gate(ReplayKind::Ry(f64::NAN), 0)),
				(
					"an infinite phase",
					ReplayGate {
						target: None,
						..gate(ReplayKind::Phase(f64::INFINITY), 0)
					},
				),
				("a phase with a target", gate(ReplayKind::Phase(0.1), 0)),
				(
					"a gate without a target",
					ReplayGate {
						target: None,
						..HADAMARD
					},
				),
				(
					"a target among the controls",
					ReplayGate {
						target: Some(0),
						..CONTROLLED_X
					},
				),
				(
					"a control value outside its mask",
					ReplayGate {
						control_value: 2,
						..HADAMARD
					},
				),
				("a target outside the register", gate(ReplayKind::X, 2)),
				(
					"a control outside the register",
					ReplayGate {
						control_mask: 4,
						..HADAMARD
					},
				),
			] {
				let error = support::rejection(
					&mut register,
					|| environment.allocated_bytes(),
					|register| executor.replay(register, stream(&[HADAMARD, gate])),
				)
				.with_failure_message(|| defect.to_owned())?;
				verify_that!(
					matches!(error, Error::Runtime(quest::Error::Value(_))),
					eq(true)
				)
				.with_failure_message(|| format!("{defect}: {error}"))?;
			}
			executor.replay(&mut register, stream(&[HADAMARD]))?;
			is_state(&register, [FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0., 0.])
		},
	)
}

#[gtest]
fn a_register_of_another_width_is_rejected() -> Result<()> {
	support::isolated("a_register_of_another_width_is_rejected", |environment| {
		let mut narrow = environment.state_vector(QubitCount::new(1)?)?;
		let mut executor = ReplayGateExecutor::new(environment, QubitCount::new(2)?)?;
		narrow.init_zero()?;
		let error = support::rejection(
			&mut narrow,
			|| environment.allocated_bytes(),
			|register| executor.replay(register, stream(&[HADAMARD])),
		)?;
		verify_that!(
			matches!(error, Error::Runtime(quest::Error::RegisterMismatch)),
			eq(true)
		)
	})
}

/// Two streams and the caller's own work, in one step of the caller's.
#[gtest]
fn both_halves_run_inside_the_callers_step() -> Result<()> {
	support::isolated("both_halves_run_inside_the_callers_step", |environment| {
		let count = QubitCount::new(2)?;
		let mut register = environment.state_vector(count)?;
		let mut executor = ReplayGateExecutor::new(environment, count)?;
		register.init_zero()?;
		let mut gates = [0; 2];
		let before = support::next_sequence(environment)?;
		environment.step(Operation::Replay, &[], |step| -> quest::qsvt::Result<_> {
			let first = executor.admit(&register, stream(&[HADAMARD]))?;
			let second = executor.admit(&register, stream(&[CONTROLLED_X, HADAMARD]))?;
			gates = [first.gates(), second.gates()];
			step.commit((first, second), |(first, second), effect| {
				executor.apply_admitted(effect, &mut register, &first, stream(&[HADAMARD]))?;
				executor.apply_admitted(
					effect,
					&mut register,
					&second,
					stream(&[CONTROLLED_X, HADAMARD]),
				)
			})
		})?;
		verify_that!(support::next_sequence(environment)? - before, eq(2))?;
		verify_that!(gates, eq([1, 2]))?;
		is_state(&register, [0.5, 0.5, 0.5, -0.5])
	})
}

#[gtest]
fn a_changed_gate_count_after_admission_fails_the_effect() -> Result<()> {
	support::isolated(
		"a_changed_gate_count_after_admission_fails_the_effect",
		|environment| {
			let count = QubitCount::new(2)?;
			let mut register = environment.state_vector(count)?;
			let mut executor = ReplayGateExecutor::new(environment, count)?;
			for later in [1, 3] {
				register.init_zero()?;
				let visits = Cell::new(0);
				let outcome = executor.replay(&mut register, |visit| {
					let gates = if visits.replace(visits.get() + 1) == 0 {
						2
					} else {
						later
					};
					(0..gates).try_for_each(|_| visit(HADAMARD))
				});
				verify_that!(visits.get(), eq(2))?;
				verify_that!(outcome.is_err(), eq(true))?;
				verify_that!(
					matches!(
						register.snapshot(),
						Err(quest::Error::IndeterminateRegister)
					),
					eq(true)
				)?;
			}
			register.accept_indeterminate_state();
			executor.replay(&mut register, stream(&[HADAMARD]))?;
			register.snapshot()?;
			Ok(())
		},
	)
}

#[gtest]
fn a_replay_panic_leaves_the_register_indeterminate_only_after_admission() -> Result<()> {
	support::isolated(
		"a_replay_panic_leaves_the_register_indeterminate_only_after_admission",
		|environment| {
			use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

			let count = QubitCount::new(2)?;
			let mut register = environment.state_vector(count)?;
			let mut executor = ReplayGateExecutor::new(environment, count)?;
			let amplitudes = [
				Complex64::new(0.5, -0.5),
				Complex64::new(-0.5, 0.5),
				Complex64::default(),
				Complex64::default(),
			];
			for during_effect in [false, true] {
				register.init_pure(&amplitudes)?;
				let admitted = Cell::new(false);
				let result = catch_unwind(AssertUnwindSafe(|| {
					executor.replay(&mut register, |visit| {
						visit(HADAMARD)?;
						if admitted.replace(true) == during_effect {
							panic_any("gate stream panic");
						}
						Ok(())
					})
				}));
				let payload = result.err().or_fail()?;
				expect_eq!(payload.downcast_ref::<&str>(), Some(&"gate stream panic"));
				if during_effect {
					expect_true!(matches!(
						register.snapshot(),
						Err(quest::Error::IndeterminateRegister)
					));
					expect_true!(matches!(
						executor.replay(&mut register, stream(&[HADAMARD])),
						Err(Error::Runtime(quest::Error::IndeterminateRegister))
					));
				} else {
					expect_eq!(register.amplitudes(0, 4)?, amplitudes);
				}
			}
			register.init_zero()?;
			executor.replay(&mut register, stream(&[HADAMARD]))?;
			is_state(&register, [FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0., 0.])
		},
	)
}

#[gtest]
fn replay_refuses_an_indeterminate_register_even_with_prior_admission() -> Result<()> {
	support::isolated(
		"replay_refuses_an_indeterminate_register_even_with_prior_admission",
		|environment| {
			let count = QubitCount::new(2)?;
			let mut register = environment.state_vector(count)?;
			let mut executor = ReplayGateExecutor::new(environment, count)?;
			let admission = executor.admit(&register, stream(&[HADAMARD]))?;
			let mut apply = |gates: &[ReplayGate]| {
				environment.step(Operation::Replay, &[], |step| {
					step.commit((), |(), effect| {
						executor.apply_admitted(effect, &mut register, &admission, stream(gates))
					})
				})
			};
			expect_true!(apply(&[]).is_err());
			expect_true!(matches!(
				apply(&[HADAMARD]),
				Err(Error::Runtime(quest::Error::IndeterminateRegister))
			));
			expect_true!(matches!(
				executor.admit(&register, stream(&[HADAMARD])),
				Err(Error::Runtime(quest::Error::IndeterminateRegister))
			));
			Ok(())
		},
	)
}
