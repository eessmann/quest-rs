//! Negative controls deliberately change the order of two effects.
//! Execution is always through independently verified candidates.
use super::super::{CompileLimits, InterpreterLimits, RunInputs, Vector, import, vector::Effect};
use super::{Execution, compare};
use crate::{
	classical::ScalarValue,
	ssa::{VerifiedProgram, linear},
	vm::{
		ClassicalValue,
		linear::{Interpreter, prepare_dispatch},
		reference,
	},
};
use googletest::{Result, prelude::*};

const SAMPLE: &str = "qubit a; qubit b; h a; h b; measure a; output bit answer = measure b;";
const FAILURE: &str = "qubit q; reset q; output int bad = 1 / 0;";

fn reversed(source: &VerifiedProgram, rethread: bool) -> Result<linear::Program> {
	let limits = CompileLimits::default();
	let mut program = source
		.clone()
		.into_linear(limits)?
		.verify(limits)?
		.into_unverified();
	verify_eq!(program.blocks.len(), 1)?;
	let block = program.blocks.first_mut().or_fail()?;
	let items = &mut block.instructions;
	let mut ordered = items
		.iter()
		.enumerate()
		.filter_map(|(i, item)| item.order.map(|_| i));
	let (first, second) = (ordered.next().or_fail()?, ordered.next().or_fail()?);
	// Move the first effect past the second. Leave intervening producers
	// before their consumers and thread the existing tokens in the new order.
	let pair = items.get_mut(first..=second).or_fail()?;
	if rethread {
		let (left, rest) = pair.split_first_mut().or_fail()?;
		std::mem::swap(&mut left.order, &mut rest.last_mut().or_fail()?.order);
	}
	pair.rotate_left(1);
	Ok(program)
}

fn run_both(candidate: linear::Program, width: usize) -> Result<[(Execution, Vector); 2]> {
	let program = candidate.verify(CompileLimits::default())?;
	let inputs = RunInputs::default();
	let dispatch = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
	let vm = Interpreter::default();
	let mut direct = Vector::new(width, 0, 0);
	let mut replay = direct.clone();
	Ok([
		(vm.run(&program, &mut direct, &inputs, &[]), direct),
		(
			vm.run_prepared(&program, &dispatch, &mut replay, &inputs, &[]),
			replay,
		),
	])
}

#[gtest]
fn changing_measurement_order_changes_the_seeded_output() -> Result<()> {
	let source = import("sampling", SAMPLE)?.into_typed().into_ssa()?;
	super::exercise(&source, &RunInputs::default(), &super::Expected::Complete)?;
	let mut initial = Vector::new(2, 0, 0);
	let reference = reference::run(
		source.program(),
		&mut initial,
		&RunInputs::default(),
		&[],
		InterpreterLimits::default(),
	);
	let output = |bit| -> Result<_> { Ok(ClassicalValue::Scalar(ScalarValue::bitstring(bit)?)) };
	verify_eq!(
		initial.effects,
		[Effect::Measure(0, false), Effect::Measure(1, true)]
	)?;
	verify_eq!(
		reference.as_ref().or_fail()?.outputs.get("answer"),
		Some(&output("1")?)
	)?;
	for (actual, backend) in run_both(reversed(&source, true)?, 2)? {
		verify_eq!(
			backend.effects,
			[Effect::Measure(1, false), Effect::Measure(0, true)]
		)?;
		verify_eq!(
			actual.as_ref().or_fail()?.outputs.get("answer"),
			Some(&output("0")?)
		)?;
		verify_true!(compare((&reference, &initial), (&actual, &backend)).is_err())?;
	}
	Ok(())
}

#[gtest]
fn moving_a_reset_past_division_by_zero_changes_progress_and_the_next_draw() -> Result<()> {
	let source = import("failure", FAILURE)?.into_typed().into_ssa()?;
	let mut initial = Vector::new(1, 0, 0);
	let reference = reference::run(
		source.program(),
		&mut initial,
		&RunInputs::default(),
		&[],
		InterpreterLimits::default(),
	);
	let cause = super::Expected::Value(crate::classical::ValueError::DivisionByZero);
	super::exercise(&source, &RunInputs::default(), &cause)?;
	verify_eq!(super::outcome(&reference)?, cause)?;
	let original = reference.as_ref().err().or_fail()?;
	verify_eq!(original.completed_resets, 1)?;
	verify_eq!(initial.effects, [Effect::Reset(0, false)])?;
	for (actual, backend) in run_both(reversed(&source, true)?, 1)? {
		verify_eq!(super::outcome(&actual)?, cause)?;
		let error = actual.as_ref().err().or_fail()?;
		verify_eq!(error.span, original.span)?;
		verify_eq!(error.completed_resets, 0)?;
		verify_true!(backend.effects.is_empty())?;
		verify_ne!(backend.stream, initial.stream)?;
		verify_true!(compare((&reference, &initial), (&actual, &backend)).is_err())?;
	}
	Ok(())
}

#[gtest]
fn reversing_the_effects_without_rethreading_the_order_token_is_invalid() -> Result<()> {
	for text in [SAMPLE, FAILURE] {
		let source = import("stale token", text)?.into_typed().into_ssa()?;
		let candidate = reversed(&source, false)?;
		let error = candidate.verify(CompileLimits::default()).err().or_fail()?;
		verify_eq!(error.kind, crate::semantic::ErrorKind::InvalidIr)?;
	}
	Ok(())
}
