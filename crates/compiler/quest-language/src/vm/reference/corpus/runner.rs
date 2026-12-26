//! Compare only observations guaranteed by ADR 0027. Failed registers never
//! reach the amplitude checker, and a backend error is always a test failure.
use super::{C, Vector};
use crate::{
	classical::ValueError,
	ssa::VerifiedProgram,
	vm::{
		Interpreter, InterpreterLimits, RunInputs, RunOutput, RuntimeCause, RuntimeError,
		prepare_dispatch,
	},
};
use googletest::{Result, prelude::*};
use std::{f64::consts::FRAC_1_SQRT_2, io};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Expected {
	Complete,
	Alias,
	Value(ValueError),
	ZeroStep,
	StepLimit,
}

type Execution = std::result::Result<RunOutput, RuntimeError<io::Error>>;

fn outcome(run: &Execution) -> Result<Expected> {
	Ok(match run {
		Ok(_) => Expected::Complete,
		Err(error) => match &error.cause {
			RuntimeCause::Value(value) => Expected::Value(value.clone()),
			RuntimeCause::Alias => Expected::Alias,
			RuntimeCause::StepLimit => Expected::StepLimit,
			RuntimeCause::Assertion(message) if message == "range step cannot be zero" => {
				Expected::ZeroStep
			}
			_ => {
				return Err(
					io::Error::other(format!("unexpected execution error {error:?}")).into(),
				);
			}
		},
	})
}

// RunOutput checks keys, types and shapes, but f64 equality collapses signed zero.
fn float_bits(
	expected: &crate::vm::ClassicalValue,
	actual: &crate::vm::ClassicalValue,
) -> Result<()> {
	use crate::vm::ClassicalValue::{Array, Scalar};
	match (expected, actual) {
		(Scalar(a), Scalar(b)) if matches!(a.ty(), crate::classical::ScalarType::Float(_)) => {
			verify_eq!(a.to_f64()?.to_bits(), b.to_f64()?.to_bits())?;
		}
		(Array(a), Array(b)) => {
			for (left, right) in a.iter().zip(b) {
				float_bits(left, right)?;
			}
		}
		_ => {}
	}
	Ok(())
}

fn compare((reference, a): (&Execution, &Vector), (other, b): (&Execution, &Vector)) -> Result<()> {
	verify_eq!(outcome(reference)?, outcome(other)?)?;
	verify_eq!(a.effects, b.effects)?;
	// The next draw is a pure function of this stream position and seed.
	verify_eq!(a.stream, b.stream)?;
	match (reference, other) {
		(Ok(expected), Ok(output)) => {
			verify_eq!(expected, output)?;
			for (left, right) in expected.outputs.values().zip(output.outputs.values()) {
				float_bits(left, right)?;
			}
			b.check(&a.state)
		}
		(Err(expected), Err(error)) => {
			verify_eq!(expected.span, error.span)?;
			verify_eq!(
				expected.completed_measurements,
				error.completed_measurements
			)?;
			verify_eq!(expected.completed_resets, error.completed_resets)?;
			let context = |err: &RuntimeError<io::Error>| {
				err.context
					.iter()
					.map(|frame| (frame.region.index(), frame.block.index()))
					.collect::<Vec<_>>()
			};
			verify_eq!(context(expected), context(error))
		}
		_ => fail!("different execution outcomes"),
	}
}

pub(super) fn exercise(
	program: &VerifiedProgram,
	inputs: &RunInputs,
	expected: &Expected,
) -> Result<()> {
	let compile = crate::semantic::CompileLimits::default();
	let linear = program.clone().into_linear(compile)?.verify(compile)?;
	verify_eq!(linear.requirements(), program.requirements())?;
	verify_eq!(linear.reachable_oracles(), program.reachable_oracles())?;
	verify_eq!(linear.reachable_payloads(), program.reachable_payloads())?;
	verify_eq!(linear.reachable_reset(), program.reachable_reset())?;
	let width: usize = program
		.slots()
		.iter()
		.filter_map(|s| match s.ty {
			crate::ssa::Type::Qubit(count) if !s.reference => Some(count),
			_ => None,
		})
		.sum();
	verify_that!(width, le(64))?;
	let mut limits = InterpreterLimits::default();
	if *expected == Expected::StepLimit {
		limits.steps = 128;
	}
	let prepared = prepare_dispatch(program, &[], InterpreterLimits::default())?;
	let vm = Interpreter::new(limits);
	let columns = if width <= 3 { 1_u64 << width } else { 1 };
	let mut starts = (0..columns)
		.map(|basis| Vector::new(width, basis, 0))
		.collect::<Vec<_>>();
	if width != 0 {
		let mut plus = Vector::new(width, 0, 3);
		let ones = u64::MAX >> 64usize.saturating_sub(width);
		plus.state = [
			(0, C::from(FRAC_1_SQRT_2)),
			(ones, C::new(0., FRAC_1_SQRT_2)),
		]
		.into();
		starts.push(plus);
	}
	for initial in starts {
		let mut old = initial.clone();
		let mut current = initial.clone();
		let mut prepared_state = initial;
		let reference = super::super::run(program.program(), &mut old, inputs, &[], limits);
		verify_eq!(&outcome(&reference)?, expected)?;
		if let Ok(output) = &reference {
			verify_eq!(output.allocated_qubits, width)?;
		}
		let direct = vm.run(program, &mut current, inputs, &[]);
		compare((&reference, &old), (&direct, &current))?;
		let replay = vm.run_prepared(program, &prepared, &mut prepared_state, inputs, &[]);
		compare((&reference, &old), (&replay, &prepared_state))?;
	}
	Ok(())
}

#[gtest]
fn comparison_detects_signed_zero_in_an_otherwise_identical_output() -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue},
		vm::ClassicalValue,
	};
	let program = super::import("signed zero", "input float x; output float answer = x;")?
		.into_typed()
		.into_ssa()?;
	let run = |x| -> Result<_> {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"x",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, x)?),
		)?;
		let mut backend = Vector::new(0, 0, 0);
		let result = super::super::run(
			program.program(),
			&mut backend,
			&inputs,
			&[],
			InterpreterLimits::default(),
		);
		Ok((result, backend))
	};
	let (positive, first) = run(0.0)?;
	let (negative, second) = run(-0.0)?;
	verify_true!(positive.is_ok() && negative.is_ok())?;
	verify_true!(compare((&positive, &first), (&negative, &second)).is_err())
}
