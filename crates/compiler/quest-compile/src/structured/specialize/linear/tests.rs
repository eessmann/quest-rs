use super::specialize_graph;
use crate::classical::fixtures::{Recorder, compile, integer};
use googletest::prelude::*;
use quest_language::{
	semantic::CompileLimits,
	vm::{
		ClassicalValue, InterpreterLimits, RunInputs, RuntimeCause,
		linear::{Interpreter, prepare_dispatch},
	},
};

#[gtest]
fn binding_an_array_does_not_discharge_a_checked_take() -> Result<()> {
	let program = compile(
		"input array[int,2] a; input int i; qubit[2] q; bit b=measure q[0]; cx q[a[0]],q[i]; reset q;",
	)?;
	let before = program.snapshot();
	let mut inputs = RunInputs::default();
	inputs.insert("a", ClassicalValue::Array(vec![integer(1)?, integer(0)?]))?;
	inputs.insert("i", integer(-1)?)?;
	let vm = Interpreter::default();
	let original = vm
		.run(&program, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	let bytes = program.retained_bytes()?;
	let (bound, record) =
		specialize_graph(program, &inputs, true, bytes, CompileLimits::default())?;
	verify_eq!(record.input, before)?;
	verify_eq!(record.output, bound.snapshot())?;
	verify_eq!(record.bindings.len(), 2)?;
	let prepared = prepare_dispatch(&bound, &[], InterpreterLimits::default())?;
	let mut backend = Recorder::default();
	let failure = vm
		.run_prepared(&bound, &prepared, &mut backend, &RunInputs::default(), &[])
		.err()
		.or_fail()?;
	verify_true!(matches!(failure.cause, RuntimeCause::Alias))?;
	verify_eq!(failure.span, original.span)?;
	verify_eq!(failure.completed_measurements, 1)?;
	verify_eq!(failure.completed_resets, 0)?;
	verify_true!(backend.0.is_empty())?;
	Ok(())
}

#[gtest]
fn an_index_computed_from_a_bound_input_still_fails_at_its_use() -> Result<()> {
	let program = compile(
		"input array[int,2] a; input int i; qubit q; rx(a[0]) q; reset q; output int value=a[i+1]; bit b=measure q;",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert("a", ClassicalValue::Array(vec![integer(1)?, integer(2)?]))?;
	inputs.insert("i", integer(1)?)?;
	let vm = Interpreter::default();
	let original = vm
		.run(&program, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	let bytes = program.retained_bytes()?;
	let (bound, _) = specialize_graph(program, &inputs, true, bytes, CompileLimits::default())?;
	let prepared = prepare_dispatch(&bound, &[], InterpreterLimits::default())?;
	verify_eq!(prepared.gates().count(), 1)?;
	let failure = vm
		.run_prepared(
			&bound,
			&prepared,
			&mut Recorder::default(),
			&RunInputs::default(),
			&[],
		)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		failure.cause,
		RuntimeCause::Value(quest_language::classical::ValueError::Index {
			index: 2,
			length: 2
		})
	))?;
	verify_eq!(failure.span, original.span)?;
	verify_eq!(failure.completed_measurements, 0)?;
	verify_eq!(failure.completed_resets, 1)?;
	Ok(())
}

#[gtest]
fn partial_binding_rejects_wrong_shapes_and_over_budget_edits() -> Result<()> {
	let program = compile("input array[int,2] a; input int i; output int value=a[i];")?;
	let bytes = program.retained_bytes()?;
	let limits = CompileLimits::default();
	let mut wrong = RunInputs::default();
	wrong.insert("a", ClassicalValue::Array(vec![integer(1)?]))?;
	verify_true!(matches!(
		specialize_graph(program.clone(), &wrong, false, bytes, limits),
		Err(crate::LanguageError::Unsupported(
			"immutable input type or shape"
		))
	))?;
	let mut inputs = RunInputs::default();
	inputs.insert("a", ClassicalValue::Array(vec![integer(4)?, integer(8)?]))?;
	verify_true!(matches!(
		specialize_graph(program.clone(), &inputs, true, bytes, limits),
		Err(crate::LanguageError::Unsupported("missing immutable input"))
	))?;
	verify_true!(matches!(
		specialize_graph(
			program.clone(),
			&inputs,
			false,
			bytes,
			CompileLimits {
				storage_bytes: bytes,
				..limits
			}
		),
		Err(crate::LanguageError::Budget(_))
	))?;
	let (bound, record) = specialize_graph(program, &inputs, false, bytes, limits)?;
	verify_eq!(record.bindings.len(), 1)?;
	verify_true!(
		specialize_graph(
			bound.clone(),
			&inputs,
			false,
			bound.retained_bytes()?,
			limits
		)
		.is_err()
	)?;
	let mut remaining = RunInputs::default();
	remaining.insert("i", integer(1)?)?;
	let result = Interpreter::default().run(&bound, &mut Recorder::default(), &remaining, &[])?;
	verify_eq!(result.outputs.get("value"), Some(&integer(8)?))?;
	Ok(())
}
