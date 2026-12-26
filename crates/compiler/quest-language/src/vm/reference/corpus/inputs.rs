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

fn cases(text: &str) -> Vec<Row> {
	let compact = |s: &str| s.split_whitespace().collect::<String>();
	let source = compact(text);
	let has = |snippet: &str| source.contains(&compact(snippet));
	let ok: Row = (&[], Complete);
	let division = Value(DivisionByZero);
	match source.as_str() {
		"inputinti;inputintj;qubit[2]q;pow(0)@cxq[i],q[j];" => vec![
			ok,
			(&[("i", 1), ("j", -1)], ZeroPowerAlias),
			(&[("i", 1), ("j", -3)], index(-3, 2)),
		],
		"while(true){}" | "qubitq;while(true){xq;}" | "qubitq;while(true){rz(0.17)q;}" => {
			vec![(&[], StepLimit)]
		}
		_ if has("cx q[i],q[1];") && has("input int i;") => {
			vec![ok, (&[("i", -1)], Alias), (&[("i", -3)], index(-3, 2))]
		}
		_ if has("pi/0)") || has("count/zero;") => vec![(&[], division)],
		_ if has("9223372036854775807+1") => vec![(&[], Value(Overflow))],
		_ if has("sqrt(-1.0)") => vec![(&[], Value(NonFinite))],
		_ if has("barrier q[1], q[1];") => vec![(&[], Alias)],
		_ if has("def quotient(") => vec![
			(&[("divisor", -1)], Complete),
			(&[("divisor", 0)], division),
			(&[("divisor", 1)], index(2, 1)),
		],
		_ if has("int j=int(sqrt(9.0))") => vec![(&[], index(3, 2))],
		_ if has("touch(rows[j+1],rows[j+1])") => vec![(&[], Alias)],
		_ if has("int unused=1/d;") => vec![ok, (&[("d", 0)], division)],
		_ if has("cx q[a[0]],q[i]") => vec![ok, (&[("i", -1)], Alias)],
		_ if has("value=a[i+1]") => vec![ok, (&[("i", 1)], index(2, 2))],
		_ if has("int a=10/x;") => vec![ok, (&[("n", 0)], division)],
		_ if has("output int answer = xs[i];") => {
			vec![ok, (&[("i", -1)], Complete), (&[("i", 2)], index(2, 2))]
		}
		_ if has("input int divisor;") => vec![ok, (&[("divisor", 0)], division)],
		_ if has("def inner(qubit") => vec![
			(&[("index", 1)], division),
			(&[("index", -2)], Alias),
			(&[("index", 2)], index(2, 2)),
		],
		_ if has("def check(qubit a,") => vec![
			(&[("i", 1)], Complete),
			(&[("i", 0)], Alias),
			(&[("i", 0), ("j", 2), ("k", 4)], index(2, 2)),
		],
		_ if has("ccx q[1], q[i], r[j]") => vec![
			ok,
			(&[("i", -1)], Alias),
			(&[("i", -1), ("j", 3)], index(3, 3)),
		],
		_ if has("ctrl @ pair r[i]") => vec![
			(&[("j", 0)], Complete),
			(&[("j", -1)], Alias),
			(&[("i", 4), ("j", -3)], index(-3, 2)),
		],
		_ if has("pow(0) @ pair") => vec![ok, (&[("i", 1), ("j", -1)], Alias)],
		_ if has("touch(values[i]") => vec![ok, (&[("j", 0)], Alias)],
		_ if has("input int point;") => vec![
			ok,
			(&[("point", 1)], Value(DivisionByZero)),
			(&[("point", 2)], Value(DivisionByZero)),
			(&[("point", 3)], Value(DivisionByZero)),
			(&[("point", 5)], division),
		],
		_ if has("1 / (target - 2)") => vec![ok, (&[("target", 2)], index(2, 2))],
		_ if has("input int step;") => vec![ok, (&[("step", 0)], ZeroStep)],
		_ if has("input int keep;") => {
			vec![ok, (&[("keep", 1)], Complete), (&[("keep", 2)], Complete)]
		}
		_ if has("input int stop;") => vec![ok, (&[("stop", 7)], Complete)],
		_ if has("let held = q[i]") => {
			vec![ok, (&[("i", -1)], Complete), (&[("i", 3)], index(3, 3))]
		}
		_ if has("input int index;") => vec![ok, (&[("index", -1)], Complete)],
		_ if has("input int x;") => vec![ok, (&[("x", 0)], Complete), (&[("x", 4)], Complete)],
		_ if has("input int value;") => vec![ok, (&[("value", 0)], Complete)],
		_ if has("input float stop;") => vec![(&[], Value(Overflow))],
		_ => vec![ok],
	}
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

pub(super) fn exercise(text: &str, program: &crate::vm::reference::Comparison) -> Result<()> {
	let inputs = program
		.draft
		.slots
		.iter()
		.filter(|s| s.interface == Interface::Input)
		.collect::<Vec<_>>();
	let both = inputs
		.iter()
		.any(|s| s.ty == Type::Scalar(ScalarType::Bool));
	for (row, expected) in cases(text) {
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
			super::runner::exercise(program, &values, &expected)
				.with_failure_message(|| format!("inputs {values:?}"))?;
		}
	}
	Ok(())
}
