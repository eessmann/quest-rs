//! Source and typed-builder comparisons for the pre-promotion interpreter.
//! See README.md for source coverage and orders.md for the linear comparisons.

mod built;
mod discovery;
#[cfg(feature = "templates")]
mod export;
mod generated;
mod inputs;
mod numerical;
mod orders;
mod runner;
#[cfg(feature = "templates")]
mod templates;
mod vector;

use crate::{
	SourceId, SourceSnapshot, Stage,
	classical::ScalarValue,
	qasm::{self, IncludeResolver, ResolveError},
	semantic::CompileLimits,
	vm::{ClassicalValue, InterpreterLimits, RunInputs},
};
use googletest::{Result, prelude::*};
use num_complex::Complex64 as C;
use std::collections::{BTreeMap, BTreeSet};
use vector::Vector;

struct Includes;

impl IncludeResolver for Includes {
	fn resolve(
		&mut self,
		source: &SourceSnapshot,
		path: &str,
	) -> std::result::Result<SourceSnapshot, ResolveError> {
		let (id, text) = match path {
			"a.inc" => (2, "include \"b.inc\"; gate local t { base t; }"),
			"b.inc" => (3, "gate base t { x t; }"),
			"bad.inc" => (4, "qubit q; missing q;"),
			_ => return qasm::StandardLibrary::new(SourceId::new(5)).resolve(source, path),
		};
		Ok(SourceSnapshot::new(SourceId::new(id), path, text))
	}
}

fn rejection(name: &str, text: &str) -> Option<Stage> {
	let stored = name.ends_with("semantic/stored/tests.rs")
		|| name.ends_with("semantic/template/storage/tests.rs")
		|| name.ends_with("semantic/template/storage/tests/limits.rs");
	if matches!(
		text,
		"qubit[ q;"
			| "defcal x $0 {}"
			| "delay[10ns] q;"
			| "while (true) {"
			| "qubit q; x $0;"
			| "include x;"
			| "if (true) { include \"a.inc\"; }"
			| "a; reset q"
	) || text.contains("include \"library.inc\";")
		// A source identifier cannot stand in for a Rust capture token.
		|| (name.ends_with("semantic/declarations/tests.rs") && text.contains(" = capture_"))
		|| (stored && text.contains("routine ") && text.contains(" = capture_"))
	{
		Some(Stage::Parsing)
	} else if name.contains("quest-compile/tests/ui/")
		|| (stored && (text.contains("capture_") || text.ends_with("@ outer q;")))
		|| text == "include \"bad.inc\";"
		|| include_str!("rejected.txt").lines().any(|s| s == text)
	{
		Some(Stage::Admission)
	} else {
		None
	}
}

fn generated_part(text: &str) -> bool {
	matches!(
		text,
		"qubit a; qubit b; t a; {between} t b;"
			| "barrier a,b;"
			| "reset a;"
			| "qubit q; h q; {}"
			| "qubit q; for int i in [0:99] {{ {body} }}"
			| "qubit q; {}"
			| "x q; t q; x q; t q;"
			| "qubit[16] q;"
			| "output int answer = {}{value};"
			| "routine unused[{width}] = capture_0; gate f q {{ }} qubit q; pow({repeat}) @ f q;"
			| "const bool answer = {expression}; qubit q;"
			| "input array[int{}] a;"
			| "input bool flag; qubit q;"
			| "if (flag) { x q; } else { h q; }"
			| "gate turn q {{ s q; }} qubit q; pow({count}) @ {operation} q;"
			| "input {ty} bad; {ty} copy = bad; qubit q; pow(2) @ x q;"
			| "qubit q; h q; output bool {name}=true;"
			| "qubit[{qubits}] q;"
			| "cx data[i], data[i+1]; h data[0];"
			| "if (i != pivot) { cx data[pivot], data[i]; }"
	) || text.starts_with("def trial(qubit target, float bound) {{")
}

fn import(name: &str, text: &str) -> qasm::Result<qasm::ImportedModule> {
	let source = SourceSnapshot::new(SourceId::new(1), name, text);
	qasm::import(
		source,
		&mut Includes,
		qasm::ImportLimits::default(),
		CompileLimits::default(),
	)
}

#[gtest]
fn repository_corpus() -> Result<()> {
	let mut rejections: BTreeSet<_> = include_str!("rejected.txt").lines().collect();
	let mut scenarios = BTreeMap::new();
	let mut pending = BTreeSet::new();
	for line in include_str!("scenarios.txt").lines() {
		let (id, rest) = line.split_once(' ').or_fail()?;
		let (count, source) = rest.split_once(' ').or_fail()?;
		verify_true!(pending.insert(id))?;
		verify_true!(
			scenarios
				.insert(source, (id, count.parse::<usize>()?))
				.is_none()
		)?;
	}
	let mut manifest = BTreeMap::<String, [usize; 4]>::new();
	for (name, text) in discovery::discover()?.sources {
		let key = text.trim();
		let [run, reject, expand, capture] = manifest.entry(name.clone()).or_default();
		if key.contains("$ {") {
			numerical::captures::exercise(&name, key)
				.with_failure_message(|| format!("{name} {text}"))
				.and_log_failure();
			*capture = capture.saturating_add(1);
		} else if generated_part(key) {
			*expand = expand.saturating_add(1);
		} else if let Some(stage) = rejection(&name, key) {
			let error = import(&name, &text)
				.err()
				.or_fail()
				.with_failure_message(|| format!("unexpected admission {name} {text}"))?;
			verify_eq!(error.stage, stage).with_failure_message(|| format!("{name} {text}"))?;
			rejections.remove(key);
			*reject = reject.saturating_add(1);
		} else {
			let module = import(&name, &text)
				.or_fail()
				.with_failure_message(|| format!("{name} {text}"))?
				.into_typed();
			*run = run.saturating_add(1);
			let source = text.split_whitespace().collect::<String>();
			let (id, count) = scenarios
				.get(source.as_str())
				.copied()
				.unwrap_or(("default", 1));
			let completed = inputs::exercise_source(id, module)
				.with_failure_message(|| format!("{name} {id} {text}"))?;
			verify_eq!(completed, count).with_failure_message(|| format!("{name} {id} {text}"))?;
			pending.remove(id);
		}
	}
	let mut observed = String::from("Run Rej Gen Cap  Source\n");
	for (path, [run, reject, expand, capture]) in manifest {
		use std::fmt::Write as _;
		writeln!(
			observed,
			"{run:3} {reject:3} {expand:3} {capture:3}  {path}"
		)?;
	}
	if observed != include_str!("inventory.txt") {
		println!("Updated source inventory\n{observed}");
	}
	verify_that!(pending, is_empty())?;
	verify_that!(rejections, is_empty())?;
	verify_eq!(observed.as_str(), include_str!("inventory.txt"))
}

fn compare_sample(
	program: &crate::vm::reference::Comparison,
	initial: Vector,
) -> Result<(crate::vm::RunOutput, Vector)> {
	use crate::vm::{Interpreter, prepare_dispatch};
	let linear = &program.checked;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let dispatch = prepare_dispatch(linear, &[], limits)?;
	let vm = Interpreter::new(limits);
	let mut reference = initial.clone();
	let expected = super::run(&program.draft, &mut reference, &inputs, &[], limits)?;
	let mut direct = initial.clone();
	let mut replay = initial;
	verify_eq!(vm.run(linear, &mut direct, &inputs, &[])?, expected)?;
	verify_eq!(
		vm.run_prepared(linear, &dispatch, &mut replay, &inputs, &[])?,
		expected
	)?;
	for state in [direct, replay] {
		verify_eq!(state.stream, reference.stream)?;
		verify_eq!(state.effects, reference.effects)?;
		state.check(&reference.state)?;
	}
	Ok((expected, reference))
}

#[gtest]
fn wide_controlled_u_and_swap_preserve_absolute_phase() -> Result<()> {
	// U(pi/2,0,pi) on |0> produces exp(i*pi/4) |+>.
	// An additional global phase of pi/2 rotates both branches.
	let program = crate::vm::reference::comparison(
		import(
			"phase",
			"qubit[63] q; h q[0]; negctrl @ U(pi/2,0,pi) q[0], q[1]; swap q[1],q[62]; gphase(pi/2);",
		)?
		.into_typed(),
	)?;
	let (output, state) = compare_sample(&program, Vector::new(63, 0, 5))?;
	expect_eq!(output.allocated_qubits, 63);
	state.check(&[
		(0, C::new(-0.353_553_390_593_273_8, 0.353_553_390_593_273_8)),
		(1, C::new(0.0, std::f64::consts::FRAC_1_SQRT_2)),
		(
			1 << 62,
			C::new(-0.353_553_390_593_273_8, 0.353_553_390_593_273_8),
		),
	])
}

#[gtest]
fn measurements_collapse_entangled_bits_and_reset_consumes_one_draw() -> Result<()> {
	use vector::Effect::{Measure, Reset};
	let program = crate::vm::reference::comparison(import(
		"sampling",
		"qubit[3] q; h q[0]; cx q[0],q[1]; h q[2]; output bit sample = measure q[1]; reset q[2]; output bit clear = measure q[2];",
	)?
	.into_typed())?;
	// SplitMix64 draws begin (0.883,0.432) and (0.113,0.700) respectively.
	for (seed, first, index) in [(0, false, 0), (3, true, 3)] {
		let (output, state) = compare_sample(&program, Vector::new(3, 0, seed))?;
		expect_eq!(output.completed_measurements, 2);
		expect_eq!(output.completed_resets, 1);
		expect_eq!(
			state.effects,
			[Measure(1, first), Reset(2, !first), Measure(2, false)]
		);
		expect_eq!(
			output.outputs.get("sample"),
			Some(&ClassicalValue::Scalar(ScalarValue::bitstring(if first {
				"1"
			} else {
				"0"
			})?))
		);
		expect_eq!(
			output.outputs.get("clear"),
			Some(&ClassicalValue::Scalar(ScalarValue::bitstring("0")?))
		);
		state.check(&[(index, C::ONE)])?;
	}
	Ok(())
}
