//! Source test cases supply real, typed values, including invalid indices.
//! The default row covers the ordinary successful invocation. Additional
//! rows exercise control-flow alternatives and the first failure on each path.
use super::runner::Expected::{self, *};
use crate::{
	classical::{
		ScalarType, ScalarValue,
		ValueError::{self, DivisionByZero, NonFinite, Overflow},
	},
	ssa::{Interface, Type},
	vm::{ClassicalValue, RunInputs},
};
use googletest::{Result, prelude::*};

type Row = (&'static [(&'static str, i128)], Expected);

fn index(index: i128, length: usize) -> Expected {
	Value(ValueError::Index { index, length })
}

fn counted() -> Vec<Row> {
	vec![
		(&[("count", 2)], Complete),
		(&[("count", -2)], Complete),
		(&[("count", 0)], Complete),
		(&[("count", 0), ("j", 0)], Alias),
		(&[("count", 0), ("j", 2), ("i", 3)], index(2, 2)),
		(&[("count", 0), ("i", 2)], index(2, 2)),
	]
}

fn unsigned_power() -> Vec<Row> {
	vec![
		(&[("count", 0)], Complete),
		(&[("count", 3)], Complete),
		(&[("count", 1)], Complete),
	]
}

fn nested_call() -> Vec<Row> {
	vec![
		(&[("theta", 0), ("count", 1)], Value(DivisionByZero)),
		(&[("theta", 0), ("count", 0)], Value(DivisionByZero)),
		(&[("theta", 1), ("count", 1)], Value(NonFinite)),
		(&[("theta", 4), ("count", 1)], Complete),
		(&[("theta", 4), ("count", 0)], Complete),
	]
}

fn cases(id: &str) -> Result<Vec<Row>> {
	let ok: Row = (&[], Complete);
	let division = Value(DivisionByZero);
	Ok(match id {
		"counted" => counted(),
		"unsigned-power" => unsigned_power(),
		"zero-builtin" => vec![
			ok,
			(&[("i", 1), ("j", -1)], ZeroPowerAlias),
			(&[("i", 1), ("j", -3)], index(-3, 2)),
		],
		"empty-loop" | "x-loop" | "rotation-loop" => {
			vec![(&[], StepLimit)]
		}
		"controlled-index" => {
			vec![ok, (&[("i", -1)], Alias), (&[("i", -3)], index(-3, 2))]
		}
		"qsvt-division" | "shared" | "worker-binding" | "rz-division" | "rx-division"
		| "count-division" => {
			vec![(&[], division)]
		}
		"qsvt-barrier" | "buffered-barrier" | "edited-barrier" | "pruned-barrier"
		| "exact-barrier" => {
			vec![(&[], BufferedBarrier)]
		}
		"missing-result" | "nested-end" => vec![(&[], MissingResult)],
		"qsvt-bound" | "buffered-bound" => vec![(&[], index(1, 1))],
		"overflow" | "loop conversion" => vec![(&[], Value(Overflow))],
		"nonfinite" => vec![(&[], Value(NonFinite))],
		"qsvt-alias" | "bound-alias" | "buffered-alias" | "checked-barrier"
		| "duplicate-barrier" | "aliased-rows" => {
			vec![(&[], Alias)]
		}
		"quotient" => vec![
			(&[("divisor", -1)], Complete),
			(&[("divisor", 0)], division),
			(&[("divisor", 1)], index(2, 1)),
		],
		"array-overflow" => vec![(&[], index(3, 2))],
		"projected-bound" => vec![(&[], index(2, 2))],
		"unused-division" => vec![ok, (&[("d", 0)], division)],
		"array-control" => vec![ok, (&[("i", -1)], Alias)],
		"array-bound" => vec![ok, (&[("i", 1)], index(2, 2))],
		"reused-division" => vec![ok, (&[("n", 0)], division)],
		"array-read" => {
			vec![ok, (&[("i", -1)], Complete), (&[("i", 2)], index(2, 2))]
		}
		"measured-divisor" | "divisor" => vec![ok, (&[("divisor", 0)], division)],
		"nested-call" => nested_call(),
		"nested" => vec![
			(&[("index", 1)], division),
			(&[("index", -2)], Alias),
			(&[("index", 2)], index(2, 2)),
		],
		"mixed-control" | "mixed" => vec![
			(&[("i", 1)], Complete),
			(&[("i", 0)], Alias),
			(&[("i", 0), ("j", 2), ("k", 4)], index(2, 2)),
		],
		"checked-toffoli" => vec![
			ok,
			(&[("i", -1)], Alias),
			(&[("i", -1), ("j", 3)], index(3, 3)),
		],
		"controlled-pair" => vec![
			(&[("j", 0)], Complete),
			(&[("j", -1)], Alias),
			(&[("i", 4), ("j", -3)], index(-3, 2)),
		],
		"zero-pair" => vec![ok, (&[("i", 1), ("j", -1)], Alias)],
		"references" => vec![ok, (&[("j", 0)], Alias)],
		"failure-order" => vec![
			ok,
			(&[("point", 1)], Value(DivisionByZero)),
			(&[("point", 2)], Value(DivisionByZero)),
			(&[("point", 3)], Value(DivisionByZero)),
			(&[("point", 5)], division),
		],
		"step-order" => vec![ok, (&[("target", 2)], index(2, 2))],
		"zero-step" | "range" => vec![ok, (&[("step", 0)], ZeroStep)],
		"keep" => {
			vec![ok, (&[("keep", 1)], Complete), (&[("keep", 2)], Complete)]
		}
		"break-reset" | "early-break" => vec![ok, (&[("stop", 7)], Complete)],
		"held" => {
			vec![ok, (&[("i", -1)], Complete), (&[("i", 3)], index(3, 3))]
		}
		"angle-index" => vec![
			ok,
			(&[("index", -1)], Complete),
			(&[("index", 3)], index(3, 2)),
		],
		"window-index" | "variable-rotation" | "pair-index" | "read-index" => {
			vec![ok, (&[("index", -1)], Complete)]
		}
		"switch" => vec![ok, (&[("x", 0)], Complete), (&[("x", 4)], Complete)],
		"branch" => vec![ok, (&[("value", 0)], Complete)],
		"repeated-adjoint" | "default" => vec![ok],
		_ => return Err(std::io::Error::other(format!("unknown scenario {id}")).into()),
	})
}

fn value(ty: &Type, n: i128, flag: bool) -> Result<ClassicalValue> {
	use ScalarType::{Angle, Bit, Bool, Float, Int, Uint};
	let scalar = match ty {
		Type::Scalar(Bool) => ScalarValue::boolean(flag),
		Type::Scalar(Int(w)) => ScalarValue::signed(*w, n)?,
		Type::Scalar(Uint(w)) => ScalarValue::unsigned(*w, u64::try_from(n)?)?,
		Type::Scalar(Angle(w)) => {
			ScalarValue::angle_bits(*w, 1_u64 << w.value().saturating_sub(1))?
		}
		Type::Scalar(Bit(w)) => ScalarValue::bitstring(&"1".repeat(usize::from(w.value())))?,
		Type::Scalar(Float(w)) => ScalarValue::floating(*w, f64::from(i32::try_from(n)?) * 0.375)?,
		Type::Array { dimensions, .. } => {
			let element = ty.indexed().or_fail()?;
			let stride = i128::try_from(dimensions.iter().skip(1).product::<usize>())?;
			return Ok(ClassicalValue::Array(
				(0..*dimensions.first().or_fail()?)
					.map(|i| {
						value(
							&element,
							i128::try_from(i)?.saturating_mul(stride).saturating_add(n),
							flag,
						)
					})
					.collect::<Result<_>>()?,
			));
		}
		_ => return Err(std::io::Error::other("invalid input type").into()),
	};
	Ok(ClassicalValue::Scalar(scalar))
}

pub(super) fn exercise_source(id: &str, module: crate::semantic::TypedModule) -> Result<usize> {
	let checked =
		crate::semantic::linked(module.syntax(), crate::semantic::CompileLimits::default())?;
	let runnable = checked.runnable().or_fail()?;
	let original = crate::vm::reference::comparison(module)?;
	exercise_rows(id, &original, |values, expected| {
		super::runner::exercise_source(&original, runnable, values, expected)
	})
}

pub(super) fn exercise(id: &str, program: &crate::vm::reference::Comparison) -> Result<usize> {
	exercise_rows(id, program, |values, expected| {
		super::runner::exercise(program, values, expected).map(|_| ())
	})
}

fn exercise_rows(
	id: &str,
	program: &crate::vm::reference::Comparison,
	run: impl Fn(&RunInputs, &Expected) -> Result<()>,
) -> Result<usize> {
	let inputs = program
		.draft
		.slots
		.iter()
		.filter(|s| s.interface == Interface::Input)
		.collect::<Vec<_>>();
	let both = inputs
		.iter()
		.any(|s| s.ty == Type::Scalar(ScalarType::Bool));
	let mut completed = 0_usize;
	for (row, expected) in cases(id)? {
		for &(name, _) in row {
			verify_true!(inputs.iter().any(|slot| slot.name == name))?;
		}
		for &flag in if both {
			&[false, true][..]
		} else {
			&[false][..]
		} {
			let mut values = RunInputs::default();
			for slot in &inputs {
				let name = slot.name.as_str();
				let n = row.iter().find(|(key, _)| *key == name).map_or(
					match name {
						"i" | "keep" | "point" | "start" => 0,
						"k" | "n" => 2,
						"count" | "end" | "stop" => 3,
						"pivot" => 31,
						_ => 1,
					},
					|(_, value)| *value,
				);
				let input = match (&slot.ty, name) {
					(Type::Scalar(ScalarType::Float(width)), "stop") => {
						ClassicalValue::Scalar(ScalarValue::floating(*width, 1e100)?)
					}
					_ => value(&slot.ty, n, flag)?,
				};
				values.insert(name, input)?;
			}
			run(&values, &expected).with_failure_message(|| format!("inputs {values:?}"))?;
		}
		completed = completed.saturating_add(1);
	}
	Ok(completed)
}
