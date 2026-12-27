//! Observe the compiler's checked invocation through direct and prepared execution.
use super::{CompileLimits, Invocation, Template};
use crate::classical::OptimizationLimits;
use crate::classical::fixtures::{Recorder, integer};
use googletest::prelude::*;
use quest_language::{
	GateKind, SourceId, SourceMap, SourceSnapshot,
	classical::{FloatWidth, ScalarValue, ValueError},
	ssa::Captures,
	syntax,
	vm::{
		ClassicalValue, GateRequest, InterpreterLimits, QuantumBackend, RunInputs, RuntimeCause,
		direct::{self, prepared::prepare_dispatch},
	},
};

mod calls;
mod limits;
mod powers;

fn compile(text: &str) -> Result<Invocation> {
	let source = SourceSnapshot::new(SourceId::new(1), "passes.qasm", text);
	let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	Ok(template.bind(&Captures::default(), &[])?)
}

#[derive(Clone, Debug, PartialEq)]
struct Gate {
	kind: GateKind,
	parameters: Vec<u64>,
	targets: Vec<usize>,
	controls: Vec<(usize, bool)>,
	inverse: bool,
}
#[derive(Default)]
struct Trace(Vec<Gate>);
impl QuantumBackend for Trace {
	type Error = std::convert::Infallible;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::result::Result<(), Self::Error> {
		self.0.push(Gate {
			kind: request.gate,
			parameters: request.parameters.iter().map(|v| v.to_bits()).collect(),
			targets: request.targets.to_vec(),
			controls: request
				.controls
				.iter()
				.map(|c| (c.qubit, c.positive))
				.collect(),
			inverse: request.inverse,
		});
		Ok(())
	}
	fn reset(&mut self, _: usize) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::result::Result<bool, Self::Error> {
		Ok(true)
	}
	fn barrier(&mut self, _: &[usize]) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
}

fn observe(invocation: &Invocation, inputs: &RunInputs) -> Result<(Vec<Gate>, usize)> {
	let entry = invocation.verified().runnable().or_fail()?;
	let run = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, run)?;
	let mut trace = Trace::default();
	let expected = direct::run(entry, &mut trace, inputs, run)?;
	let exact = InterpreterLimits {
		steps: expected.steps,
		..run
	};
	let mut replay = Trace::default();
	verify_eq!(
		direct::run_prepared(entry, &dispatch, &mut replay, inputs, exact)?,
		expected
	)?;
	verify_eq!(trace.0, replay.0)?;
	let short = InterpreterLimits {
		steps: expected.steps.checked_sub(1).or_fail()?,
		..run
	};
	let error = direct::run_prepared(entry, &dispatch, &mut Trace::default(), inputs, short)
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
	Ok((trace.0, expected.steps))
}

fn check_failure(
	invocation: &Invocation,
	inputs: &RunInputs,
	steps: usize,
	expected: impl Fn(&RuntimeCause<std::convert::Infallible>) -> bool,
) -> Result<quest_language::SourceSpan> {
	let entry = invocation.verified().runnable().or_fail()?;
	let limits = InterpreterLimits {
		steps,
		..Default::default()
	};
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
	let mut trace = Trace::default();
	let original = direct::run(entry, &mut trace, inputs, limits)
		.err()
		.or_fail()?;
	let prepared = direct::run_prepared(entry, &dispatch, &mut trace, inputs, limits)
		.err()
		.or_fail()?;
	verify_true!(trace.0.is_empty())?;
	verify_eq!(original.span, prepared.span)?;
	for failure in [&original, &prepared] {
		if !expected(&failure.cause) {
			fail!("unexpected cause {:?}", failure.cause)?;
		}
	}
	Ok(*original.span.or_fail()?)
}

#[gtest]
fn partial_array_binding_keeps_the_remaining_index_dynamic() -> Result<()> {
	let original =
		compile("input array[int,2] a; input int i; qubit[2] q; x q[i]; output int value=a[i];")?;
	let limits = CompileLimits::default();
	let mut wrong = RunInputs::default();
	wrong.insert("a", ClassicalValue::Array(vec![integer(5)?]))?;
	verify_true!(original.specialize(&wrong, false, limits).is_err())?;
	let mut first = RunInputs::default();
	first.insert("a", ClassicalValue::Array(vec![integer(7)?, integer(9)?]))?;
	verify_true!(original.specialize(&first, true, limits).is_err())?;
	let (partial, record) = original.specialize(&first, false, limits)?;
	verify_eq!(record.input, original.verified().snapshot())?;
	verify_eq!(record.output, partial.verified().snapshot())?;
	verify_ne!(record.input, record.output)?;
	verify_true!(partial.specialize(&first, false, limits).is_err())?;
	let entry = partial.verified().runnable().or_fail()?;
	let run = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, run)?;
	for (index, value, wire) in [(0, 7, 0), (-1, 9, 1)] {
		let mut inputs = RunInputs::default();
		inputs.insert("i", integer(index)?)?;
		let mut trace = Recorder::default();
		let replay = direct::run_prepared(entry, &dispatch, &mut trace, &inputs, run)?;
		verify_eq!(trace.0, [wire])?;
		verify_eq!(replay.outputs.get("value"), Some(&integer(value)?))?;
		let (full, last) = partial.specialize(&inputs, true, limits)?;
		verify_eq!(last.input, record.output)?;
		verify_eq!(last.output, full.verified().snapshot())?;
		verify_eq!(full.original().verified().snapshot(), record.input)?;
		let mut bound = Recorder::default();
		let actual = direct::run(
			full.verified().runnable().or_fail()?,
			&mut bound,
			&RunInputs::default(),
			run,
		)?;
		verify_eq!(actual.outputs, replay.outputs)?;
		verify_eq!(bound.0, trace.0)?;
	}
	Ok(())
}

#[gtest]
fn separate_template_bindings_keep_exact_angles_and_negative_zero_through_pruning() -> Result<()> {
	use quest_language::Angle;
	let source = SourceSnapshot::new(
		SourceId::new(9),
		"captured.qasm",
		"input bool take; qubit q; if (take) { rz(0.5) q; rx(0.25) q; } else { reset q; }",
	);
	let mut tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	for (index, number) in tokens
		.iter_mut()
		.filter(|token| matches!(token.kind, syntax::TokenKind::Number(_)))
		.enumerate()
	{
		number.kind = syntax::TokenKind::Capture(index);
	}
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	let bind = |value| -> Result<_> {
		let angle = Angle::pi(1, 4)?;
		let bank = Captures {
			scalars: [
				ScalarValue::floating(FloatWidth::F64, value)?,
				ScalarValue::floating(FloatWidth::F64, std::f64::consts::FRAC_PI_4)?,
			]
			.into(),
			exact: std::sync::Arc::new([(1, angle)].into()),
			..Captures::default()
		};
		Ok(template.bind(&bank, &[])?)
	};
	let first = bind(-0.0)?;
	verify_true!(template.bind(&Captures::default(), &[]).is_err())?;
	let second = bind(0.75)?;
	drop(template);
	let mut inputs = RunInputs::default();
	inputs.insert("take", ClassicalValue::Scalar(ScalarValue::boolean(true)))?;
	for (caller, value) in [(first, -0.0_f64), (second, 0.75)] {
		let (bound, _) = caller.specialize(&inputs, true, CompileLimits::default())?;
		let (optimized, report) = bound.optimize_classical(OptimizationLimits::default())?;
		verify_eq!(report.branches_simplified, 1)?;
		let (trace, _) = observe(&optimized, &RunInputs::default())?;
		verify_eq!(trace, observe(&caller, &inputs)?.0)?;
		let bits = trace
			.iter()
			.flat_map(|gate| gate.parameters.iter().copied())
			.collect::<Vec<_>>();
		verify_eq!(
			bits,
			[value.to_bits(), std::f64::consts::FRAC_PI_4.to_bits()]
		)?;
		verify_eq!(
			optimized.verified().captures().exact,
			caller.verified().captures().exact
		)?;
	}
	Ok(())
}
