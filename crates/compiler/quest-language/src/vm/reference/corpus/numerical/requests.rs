//! Observe borrowed requests on the same checked owner before and after preparation.
use super::{C, Dense, Mat};
use crate::{
	KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload,
	semantic::{self, CompileLimits},
	ssa::{Captures, InstructionKind, VerifiedRoutineProgram},
	vm::{InterpreterLimits, RunInputs, direct},
};
use googletest::prelude::*;
use std::collections::BTreeMap;

// Keep the declared physical order and replace the marked operation with
// the chosen payload. A fresh verification binds the actual capture.
fn with_payload(source: &str, payload: QuantumPayload) -> Result<VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let module = super::super::import("requests", source)?.into_typed();
	let mut program = semantic::linked(module.syntax(), limits)?.program().clone();
	let item = program
		.blocks
		.iter_mut()
		.flat_map(|block| &mut block.instructions)
		.find(|item| matches!(item.kind, InstructionKind::Barrier { .. }))
		.or_fail()?;
	item.kind = InstructionKind::Payload { capture: 11 };
	let captures = Captures {
		quantum: BTreeMap::from([(11, payload)]).into(),
		..Captures::default()
	};
	Ok(program.verify_with_captures(captures, limits)?)
}

fn check_both<const DENSITY: bool>(
	checked: &VerifiedRoutineProgram,
	mut plain: Dense<'_, DENSITY>,
	expected: &Mat<C>,
) -> Result<()> {
	let entry = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let inputs = RunInputs::default();
	let mut replay = plain.clone();
	let output = direct::run(entry, &mut plain, &inputs, limits)?;
	verify_eq!(
		direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)?,
		output
	)?;
	plain.check(expected)?;
	replay.check(expected)
}

#[gtest]
fn zero_wire_operators_distinguish_amplitude_from_density() -> Result<()> {
	let policy = MatrixPolicy::default();
	let scalar = |value| NumericalOperator::from_fn(1, policy, |_, _| value);
	let gain = C::new(0., 2.);
	let matrix = with_payload(
		"barrier;",
		QuantumPayload::Matrix {
			matrix: scalar(gain)?,
			control_states: [].into(),
		},
	)?;
	let start = [(0, C::ONE)];
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	let vector = Dense::<false>::from_banks(0, &oracles, &payloads, &start, 0);
	check_both(&matrix, vector, &faer::mat![[gain]])?;
	check_both(
		&matrix,
		Dense::<true>::from_banks(0, &oracles, &payloads, &start, 0),
		&faer::mat![[C::from(4.)]],
	)?;
	let channel = KrausChannel::new(
		vec![scalar(C::from(0.6))?, scalar(C::new(0., 0.8))?],
		1e-12,
		policy,
	)?;
	let checked = with_payload("barrier;", QuantumPayload::Channel(channel))?;
	check_both(
		&checked,
		Dense::<true>::from_banks(0, &oracles, &payloads, &start, 0),
		&faer::mat![[C::ONE]],
	)
}

#[gtest]
fn damping_the_first_target_of_a_reversed_pair_preserves_the_surviving_coherence() -> Result<()> {
	// On local bits (low, high), damp the low bit and leave the high bit alone.
	let policy = MatrixPolicy::default();
	let stay = NumericalOperator::from_fn(4, policy, |r, c| match (r, c) {
		(0, 0) | (2, 2) => C::ONE,
		(1, 1) | (3, 3) => C::from(0.6),
		_ => C::ZERO,
	})?;
	let jump = NumericalOperator::from_fn(4, policy, |r, c| match (r, c) {
		(0, 1) | (2, 3) => C::from(0.8),
		_ => C::ZERO,
	})?;
	let channel = KrausChannel::new(vec![stay, jump], 1e-12, policy)?;
	let checked = with_payload(
		"qubit[2] q; h q[1]; s q[1]; cx q[1],q[0]; barrier q[1],q[0];",
		QuantumPayload::Channel(channel),
	)?;
	// (|00> + i|11>)/sqrt(2) jumps to |01> with probability 0.8²/2.
	let expected = Mat::from_fn(4, 4, |i, j| match (i, j) {
		(0, 0) => C::from(0.5),
		(1, 1) => C::from(0.32),
		(3, 3) => C::from(0.18),
		(0, 3) => C::new(0., -0.3),
		(3, 0) => C::new(0., 0.3),
		_ => C::ZERO,
	});
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	let density = Dense::<true>::from_banks(2, &oracles, &payloads, &[(0, C::ONE)], 0);
	check_both(&checked, density, &expected)
}

#[gtest]
fn a_state_vector_rejects_an_unchosen_channel_before_reset() -> Result<()> {
	use crate::{
		classical::ScalarValue,
		vm::{ClassicalValue, RuntimeCause},
	};
	let policy = MatrixPolicy::default();
	let identity = NumericalOperator::from_fn(2, policy, |r, c| C::from(f64::from(r == c)))?;
	let checked = with_payload(
		"input bool use_channel; qubit q; reset q; if (use_channel) { barrier q; }",
		QuantumPayload::Channel(KrausChannel::new(vec![identity], -0.0, policy)?),
	)?;
	let entry = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"use_channel",
		ClassicalValue::Scalar(ScalarValue::boolean(false)),
	)?;
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	let initial = Dense::<false>::from_banks(1, &oracles, &payloads, &[(1, C::ONE)], 3);
	let mut plain = initial.clone();
	let mut replay = initial.clone();
	for result in [
		direct::run(entry, &mut plain, &inputs, limits),
		direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits),
	] {
		let error = result.err().or_fail()?;
		verify_true!(matches!(error.cause, RuntimeCause::Unsupported("channel")))?;
		verify_eq!(error.completed_resets, 0)?;
		verify_true!(error.context.is_empty())?;
	}
	plain.check(&initial.state)?;
	replay.check(&initial.state)
}
