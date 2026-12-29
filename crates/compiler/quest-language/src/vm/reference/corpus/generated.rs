//! Programs assembled by Rust expressions in tests and examples.
mod wide;
use super::{import, inputs};
use googletest::{Result, prelude::*};
use std::fmt::Write as _;

#[path = "../../../../examples/verify_ssa/sources.rs"]
mod sources;

fn check(name: &str, source: &str) -> Result<()> {
	let program = crate::vm::reference::comparison(import(name, source)?.into_typed())?;
	let id = if name == "loop conversion" {
		name
	} else {
		"default"
	};
	inputs::exercise(id, &program).with_failure_message(|| name.to_string())?;
	Ok(())
}

#[gtest]
fn verification_example_exercises_both_wide_branches_and_indexed_loops() -> Result<()> {
	check("register", &sources::branches(false)?)?;
	check("separate", &sources::branches(true)?)?;
	check(
		"indexed",
		&sources::loops("if (i != pivot) { cx data[pivot], data[i]; }"),
	)
}

#[gtest]
fn dense_clifford_examples_preserve_the_entire_state() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		vm::{ClassicalValue, RunInputs},
	};
	let changed = wide::compare(
		"straight",
		&sources::straight_line()?,
		&RunInputs::default(),
		64,
	)?;
	verify_gt!(changed, 0)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"pivot",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 31)?),
	)?;
	wide::compare(
		"adjacent",
		&sources::loops("cx data[i], data[i+1]; h data[0];"),
		&inputs,
		60,
	)?;
	Ok(())
}

#[gtest]
fn architecture_runtime_uses_all_documented_ring_widths() -> Result<()> {
	for width in [4usize, 8, 12] {
		let mut source = format!("qubit[{width}] q;\n");
		for _ in 0..width.saturating_mul(2) {
			for i in 0..width {
				let next = if i.saturating_add(1) == width {
					0
				} else {
					i.saturating_add(1)
				};
				writeln!(source, "h q[{i}]; rz(0.17) q[{i}]; cx q[{i}],q[{next}];")?;
			}
		}
		check("architecture-runtime", &source)?;
	}
	Ok(())
}

#[gtest]
fn loop_conversion_reports_the_failing_operand_in_each_iterable() -> Result<()> {
	for iterable in ["[bound:0]", "[0:bound]", "{0.0, bound}", "values"] {
		let source = format!(
			"def trial(qubit target, float bound) {{
            array[float,1] values = {{bound}};
            x target;
            for int i in {iterable} {{ h target; }}
        }}
        input float stop; qubit q; trial(q, stop);"
		);
		check("loop conversion", &source)?;
	}
	Ok(())
}

#[gtest]
fn generated_optimization_inputs_are_executed_at_their_original_sizes() -> Result<()> {
	for between in ["", "barrier a,b;", "reset a;"] {
		check(
			"forecast",
			&format!("qubit a; qubit b; t a; {between} t b;"),
		)?;
	}
	check(
		"structured optimization",
		&format!("qubit q; {}", "x q; t q; x q; t q; ".repeat(9)),
	)?;
	check(
		"retained source",
		&format!("qubit q; h q; {}", " ".repeat(4096)),
	)?;
	let mut source = String::from("qubit[16] q;");
	for wire in 0..16 {
		write!(source, "t q[{wire}];")?;
	}
	check("parallel T", &source)?;
	for pairs in [1, 500] {
		let body = "h q; h q; ".repeat(pairs);
		check(
			"portable admission",
			&format!("qubit q; for int i in [0:99] {{ {body} }}"),
		)?;
	}
	Ok(())
}

#[gtest]
fn generated_language_inputs_obey_admission_and_runtime_limits() -> Result<()> {
	check(
		"source array",
		&format!("input array[int{}] a;", ",1".repeat(257)),
	)?;
	for expression in ["false && (1 / 0 == 0)", "true || (1 / 0 == 0)"] {
		check(
			"short circuit",
			&format!("const bool answer = {expression}; qubit q;"),
		)?;
	}
	for expression in [
		"true && (1 / 0 == 0)",
		"false || (1 / 0 == 0)",
		"false && 1",
		"true || missing",
		"false && sin(true)",
	] {
		verify_eq!(
			import(
				"rejected",
				&format!("const bool answer = {expression}; qubit q;")
			)
			.unwrap_err()
			.stage,
			crate::Stage::Admission
		)?;
	}
	for count in ["2.0", "angle(0.5)", "true", "bit(true)"] {
		for operation in ["x", "turn"] {
			let invalid = format!("gate turn q {{ s q; }} qubit q; pow({count}) @ {operation} q;");
			verify_eq!(
				import("power", &invalid).unwrap_err().stage,
				crate::Stage::Admission
			)?;
		}
	}
	for ty in ["float", "angle", "bool", "bit"] {
		check(
			"power",
			&format!("input {ty} bad; {ty} copy = bad; qubit q; pow(2) @ x q;"),
		)?;
	}
	check(
		"branches",
		&format!(
			"input bool flag; qubit q;{}",
			"if (flag) { x q; } else { h q; }".repeat(150)
		),
	)?;
	for len in [1024, 1 << 20] {
		check(
			"output storage",
			&format!("qubit q; h q; output bool {}=true;", "a".repeat(len)),
		)?;
	}
	Ok(())
}
