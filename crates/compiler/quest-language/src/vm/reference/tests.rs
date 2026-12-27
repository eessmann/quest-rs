use crate::{
	GateKind, SourceId, SourceSnapshot, SourceSpan,
	classical::{ScalarValue, ValueError, Width},
	semantic::{
		CompileLimits, admit,
		builder::{Bool, Builder},
	},
	syntax::parse_source,
	vm::{
		ClassicalValue, GateRequest, Interpreter, InterpreterLimits, QuantumBackend, RunInputs,
		RunOutput, RuntimeCause, RuntimeError, prepare_dispatch,
	},
};
use googletest::prelude::*;
use std::{
	collections::{BTreeMap, BTreeSet},
	io,
};

const SOURCE: SourceId = SourceId::new(41);

// These fixtures stay in a computational basis state. Track the set of
// nonzero bits so measurement and reset have deterministic physical results.
#[derive(Default)]
struct Backend {
	ones: BTreeSet<usize>,
	gates: usize,
}

impl QuantumBackend for Backend {
	type Error = io::Error;

	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::result::Result<(), Self::Error> {
		let (GateKind::X, [target]) = (request.gate, request.targets) else {
			return Err(io::Error::other("expected a single-target X gate"));
		};
		if request
			.controls
			.iter()
			.all(|c| self.ones.contains(&c.qubit) == c.positive)
			&& !self.ones.remove(target)
		{
			self.ones.insert(*target);
		}
		self.gates = self.gates.saturating_add(1);
		Ok(())
	}

	fn measure(&mut self, qubit: usize) -> std::result::Result<bool, Self::Error> {
		Ok(self.ones.contains(&qubit))
	}

	fn reset(&mut self, qubit: usize) -> std::result::Result<(), Self::Error> {
		self.ones.remove(&qubit);
		Ok(())
	}

	fn barrier(&mut self, _: &[usize]) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
}

type Run = std::result::Result<(RunOutput, Backend), RuntimeError<io::Error>>;

fn occurrence(text: &str, token: &str) -> Result<SourceSpan> {
	let start = text.rfind(token).or_fail()?;
	let end = start.checked_add(token.len()).or_fail()?;
	Ok(SourceSpan::location(SOURCE, start..end)?)
}

fn runs(text: &str, values: &[(&str, i128)]) -> Result<[Run; 3]> {
	let source = SourceSnapshot::new(SOURCE, "reference", text);
	let program =
		crate::vm::reference::comparison(admit(parse_source(&source)?, CompileLimits::default())?)?;
	let mut inputs = RunInputs::default();
	for &(name, value) in values {
		inputs.insert(
			name,
			ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, value)?),
		)?;
	}
	execute(&program, &inputs, InterpreterLimits::default())
}

fn execute(
	program: &crate::vm::reference::Comparison,
	inputs: &RunInputs,
	limits: InterpreterLimits,
) -> Result<[Run; 3]> {
	let interpreter = Interpreter::new(limits);
	let linear = &program.checked;
	// A tight execution budget must fail during the run, after preparation.
	let prepared = prepare_dispatch(linear, &[], InterpreterLimits::default())?;
	let mut reference = Backend::default();
	let mut direct = Backend::default();
	let mut replay = Backend::default();
	Ok([
		super::run(&program.draft, &mut reference, inputs, &[], limits)
			.map(|result| (result, reference)),
		interpreter
			.run(linear, &mut direct, inputs, &[])
			.map(|result| (result, direct)),
		interpreter
			.run_prepared(linear, &prepared, &mut replay, inputs, &[])
			.map(|result| (result, replay)),
	])
}

#[gtest]
fn an_explicit_end_in_a_typed_function_fails_only_at_the_call_that_takes_it() -> Result<()> {
	for (text, returns) in [
		(
			"def f(bool flag) -> int { if (flag) { return 7; } end; } output int answer = f(true);",
			true,
		),
		(
			"def f(bool flag) -> int { if (flag) { return 7; } end; } output int answer = f(false);",
			false,
		),
	] {
		for result in runs(text, &[])? {
			if returns {
				let (output, _) = result?;
				verify_eq!(
					output.outputs.get("answer"),
					Some(&ClassicalValue::Scalar(ScalarValue::signed(
						Width::new(64)?,
						7
					)?))
				)?;
			} else {
				let error = result.err().or_fail()?;
				verify_true!(matches!(
					error.cause,
					RuntimeCause::InvalidVerifiedProgram(
						"instruction result count changed after verification"
					)
				))?;
				let call = text.rfind("f(").or_fail()?;
				verify_eq!(
					*error.span.or_fail()?,
					SourceSpan::location(SOURCE, call..call.saturating_add(1))?
				)?;
				verify_eq!(error.context.len(), 1)?;
				verify_eq!(error.block, error.context.last().map(|frame| frame.block))?;
				verify_eq!(error.completed_measurements, 0)?;
				verify_eq!(error.completed_resets, 0)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn buffered_barriers_charge_the_effect_before_reporting_the_failure() -> Result<()> {
	let text = "gate fenced a { barrier a; } qubit q; fenced q;";
	let source = SourceSnapshot::new(SOURCE, "reference", text);
	let program =
		crate::vm::reference::comparison(admit(parse_source(&source)?, CompileLimits::default())?)?;
	// Entry and callee each charge for their frame and block. The allocation,
	// call and barrier instructions use three more steps, then the effect costs one.
	for steps in [7, 8] {
		let limits = InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		};
		for result in execute(&program, &RunInputs::default(), limits)? {
			let error = result.err().or_fail()?;
			expect_eq!(error.span.as_deref(), Some(&occurrence(text, "barrier")?));
			expect_eq!(error.context.len(), 2);
			expect_eq!(error.completed_measurements, 0);
			expect_eq!(error.completed_resets, 0);
			expect_true!(
				matches!(
					(steps, &error.cause),
					(7, RuntimeCause::StepLimit)
						| (
							8,
							RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
						)
				),
				"limit {steps}: {error:?}"
			);
		}
	}
	Ok(())
}

#[gtest]
fn buffered_barriers_check_bounds_then_aliases_before_the_effect() -> Result<()> {
	for (text, invalid_index) in [
		(
			"gate fenced(index) a { barrier a,a,a[int(index)]; } qubit q; fenced(1.0) q;",
			true,
		),
		("gate fenced a { barrier a,a; } qubit q; fenced q;", false),
	] {
		for result in runs(text, &[])? {
			let error = result.err().or_fail()?;
			verify_eq!(*error.span.or_fail()?, occurrence(text, "barrier")?)?;
			verify_eq!(error.context.len(), 2)?;
			if invalid_index {
				verify_true!(matches!(
					error.cause,
					RuntimeCause::Value(ValueError::Index {
						index: 1,
						length: 1
					})
				))?;
			} else {
				verify_true!(matches!(error.cause, RuntimeCause::Alias))?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn zero_power_builtin_checks_distinctness_even_without_a_lane() -> Result<()> {
	// At aabfa1c builtins check distinctness per dispatched lane. ADR 0029
	// deliberately checks the entire selection even without dispatches.
	let text = "input int i; input int j; qubit[2] q; pow(0) @ cx q[i], q[j];";
	let [reference, direct, replay] = runs(text, &[("i", 1), ("j", -1)])?;
	expect_eq!(reference?.1.gates, 0);
	for result in [direct, replay] {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::Alias));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "pow")?);
	}
	for result in runs(text, &[("i", 1), ("j", -3)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(
			error.cause,
			RuntimeCause::Value(ValueError::Index {
				index: -3,
				length: 2
			})
		));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "pow")?);
	}
	Ok(())
}

#[gtest]
fn zero_power_gate_call_still_checks_argument_aliases() -> Result<()> {
	let text = "gate pair a,b { cx a,b; }
		input int i; input int j; qubit[2] q; pow(0) @ pair q[i], q[j];";
	for result in runs(text, &[("i", 1), ("j", -1)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::Alias));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "pow")?);
		expect_eq!(error.context.len(), 1);
	}
	Ok(())
}

#[gtest]
fn duplicate_static_barrier_fails_after_the_prior_measurement_and_reset() -> Result<()> {
	let text = "qubit[2] q; bit b = measure q[0]; reset q[1]; barrier q[1], q[1]; reset q;";
	for result in runs(text, &[])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::Alias));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "barrier")?);
		expect_eq!(error.completed_measurements, 1);
		expect_eq!(error.completed_resets, 1);
	}
	Ok(())
}

#[gtest]
fn later_index_out_of_bounds_precedes_alias_of_earlier_operands() -> Result<()> {
	let text = "input int i; input int j; qubit[2] q; qubit[3] r; ccx q[1], q[i], r[j];";
	for result in runs(text, &[("i", -1), ("j", 3)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(
			error.cause,
			RuntimeCause::Value(ValueError::Index {
				index: 3,
				length: 3
			})
		));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "ccx")?);
	}
	for result in runs(text, &[("i", -1), ("j", 2)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::Alias));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "ccx")?);
	}
	Ok(())
}

#[gtest]
fn gate_call_checks_arguments_before_external_controls_and_aliases_last() -> Result<()> {
	let text = "gate pair a,b { cx a,b; }
		input int i; input int j; qubit[2] q; qubit[3] r; ctrl @ pair r[i], q[1], q[j];";
	for (j, index, length) in [(-3, -3, 2), (-1, 4, 3)] {
		for result in runs(text, &[("i", 4), ("j", j)])? {
			let error = result.err().or_fail()?;
			expect_true!(
				matches!(error.cause, RuntimeCause::Value(ValueError::Index { index: n, length: l }) if (n, l) == (index, length))
			);
			expect_eq!(*error.span.or_fail()?, occurrence(text, "ctrl")?);
			expect_eq!(error.context.len(), 1);
		}
	}
	Ok(())
}

#[gtest]
fn input_rejection_names_the_declaration_before_any_reset() -> Result<()> {
	let text = "qubit q; reset q; input int n; output int twice = n + n;";
	for result in runs(text, &[])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(&error.cause, RuntimeCause::MissingInput(name) if name == "n"));
		expect_eq!(error.completed_resets, 0);
		expect_eq!(*error.span.or_fail()?, occurrence(text, "input")?);
	}
	Ok(())
}

#[gtest]
fn handlers_are_required_before_reset_even_on_the_unselected_branch() -> Result<()> {
	for (needs_payload, missing) in [
		(false, "oracle execution"),
		(true, "quantum payload execution"),
	] {
		let mut builder = Builder::new()?;
		let oracle = builder.oracle("op", 1, 0)?;
		let flag = builder.input::<Bool>("flag")?;
		let q = builder.qubit("q", 1)?;
		builder.reset(&q)?;
		builder.if_else(
			&builder.read(&flag)?,
			|b| {
				if needs_payload {
					b.payload(0, std::slice::from_ref(&q))?;
				}
				b.call_gate(&oracle, &[], std::slice::from_ref(&q), &[])
			},
			|_| Ok(()),
		)?;
		let program = crate::vm::reference::comparison(builder.finish(CompileLimits::default())?)?;
		let mut inputs = RunInputs::default();
		inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(false)))?;
		for result in execute(&program, &inputs, InterpreterLimits::default())? {
			let error = result.err().or_fail()?;
			expect_true!(matches!(error.cause, RuntimeCause::Unsupported(kind) if kind == missing));
			expect_eq!(error.completed_resets, 0);
			expect_true!(error.context.is_empty());
		}
	}
	Ok(())
}

#[gtest]
fn signed_broadcast_then_nested_resets_leave_only_the_skipped_bit() -> Result<()> {
	let text = "gate flip a { x a; }
        def clear(qubit[3] data, int i) { reset data[i]; }
        def mark(qubit c, qubit[3] data, int keep) {
            negctrl @ flip c, data;
            for int i in [0:2] {
                if (i == keep) { continue; }
                clear(data, i);
            }
        }
        input int keep; qubit c; qubit[3] q;
        if (keep == 1) { x c; }
        mark(c, q, keep);
        output bit[3] before = measure q;
        reset q;
        output bit[3] after = measure q;";
	for (keep, bits) in [(0, "001"), (1, "000"), (2, "100")] {
		for result in runs(text, &[("keep", keep)])? {
			let (output, _) = result?;
			expect_eq!(output.completed_measurements, 6);
			expect_eq!(output.completed_resets, 5);
			expect_eq!(output.allocated_qubits, 4);
			expect_eq!(
				output.outputs,
				BTreeMap::from([
					(
						"before".into(),
						ClassicalValue::Scalar(ScalarValue::bitstring(bits)?)
					),
					(
						"after".into(),
						ClassicalValue::Scalar(ScalarValue::bitstring("000")?)
					),
				])
			);
		}
	}
	Ok(())
}

#[gtest]
fn nested_call_reports_the_first_classical_failure_in_the_inner_body() -> Result<()> {
	let text = "def inner(qubit[2] q, int i) {
            bit b = measure q[1];
            reset q[0];
            cx q[0], q[i];
            reset q;
        }
        def outer(qubit[2] q, int i) { inner(q, i); }
        input int index; qubit[2] q;
        outer(q, index);
        output int bad = 1 / (index - index);";
	for result in runs(text, &[("index", -2)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::Alias));
		expect_eq!(error.context.len(), 3);
		expect_eq!(error.block, error.context.last().map(|frame| frame.block));
		expect_true!(error.instruction.is_some());
		expect_eq!(*error.span.or_fail()?, occurrence(text, "cx")?);
		expect_eq!(error.completed_measurements, 1);
		expect_eq!(error.completed_resets, 1);
	}
	Ok(())
}

#[gtest]
fn static_gate_and_call_aliases_are_rejected_during_admission() -> Result<()> {
	for text in [
		"qubit[2] q; cx q[0], q[0];",
		"gate pair a,b { cx a,b; } qubit[2] q; pair q[1], q[1];",
	] {
		let source = SourceSnapshot::new(SOURCE, "reference", text);
		let error = admit(parse_source(&source)?, CompileLimits::default())
			.err()
			.or_fail()?;
		expect_eq!(error.kind, crate::semantic::ErrorKind::Alias);
	}
	Ok(())
}

#[gtest]
fn execution_limits_interrupt_each_run_at_the_same_reset() -> Result<()> {
	let source = SourceSnapshot::new(
		SOURCE,
		"reference",
		"def clear(qubit q) { reset q; } qubit q; clear(q);",
	);
	let program =
		crate::vm::reference::comparison(admit(parse_source(&source)?, CompileLimits::default())?)?;
	let inputs = RunInputs::default();
	let limits = InterpreterLimits::default();
	for (steps, resets) in [(7, 0), (8, 1)] {
		for result in execute(&program, &inputs, InterpreterLimits { steps, ..limits })? {
			let error = result.err().or_fail()?;
			expect_true!(matches!(error.cause, RuntimeCause::StepLimit));
			expect_eq!(error.context.len(), 2);
			expect_eq!(error.completed_resets, resets);
		}
	}
	for result in execute(
		&program,
		&inputs,
		InterpreterLimits {
			call_frames: 1,
			..limits
		},
	)? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::FrameLimit));
		expect_eq!(error.completed_resets, 0);
	}
	for result in execute(
		&program,
		&inputs,
		InterpreterLimits {
			storage_bytes: 1,
			..limits
		},
	)? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::StorageLimit));
		expect_eq!(error.completed_resets, 0);
	}
	Ok(())
}

#[gtest]
fn alias_across_a_loop_is_checked_when_passed_to_the_callee() -> Result<()> {
	let text = "def toggle(qubit w) { x w; }
        input int i; qubit[3] q; let held = q[i];
        for int j in [0:2] {
            if (j == 0) { continue; }
            if (j == 2) { break; }
            toggle(held);
        }
        output bit[3] result = measure q;";
	for result in runs(text, &[("i", -1)])? {
		let (output, _) = result?;
		expect_eq!(
			output.outputs.get("result"),
			Some(&ClassicalValue::Scalar(ScalarValue::bitstring("100")?))
		);
	}
	for result in runs(text, &[("i", 3)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(
			error.cause,
			RuntimeCause::Value(ValueError::Index {
				index: 3,
				length: 3
			})
		));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "toggle")?);
		expect_eq!(error.context.len(), 1);
	}
	Ok(())
}

#[gtest]
fn mixed_call_checks_classical_and_quantum_reference_bounds_in_argument_order() -> Result<()> {
	let text = "def check(qubit a, qubit b, mutable array[int,2] row, qubit c) {
            reset c;
            row[0] = 1;
        }
        input int i; input int j; input int k;
        qubit[3] q; array[int,2,2] values = {{0,1},{2,3}};
        check(q[0], q[i], values[j], q[k]);";
	// A later invalid array reference wins over a qubit alias. An earlier
	// invalid qubit wins over that array. No callee effects may run.
	for (i, j, k, index, length) in [(0, 2, 4, 2, 2), (3, 2, 4, 3, 3), (0, 1, 4, 4, 3)] {
		for result in runs(text, &[("i", i), ("j", j), ("k", k)])? {
			let error = result.err().or_fail()?;
			expect_true!(matches!(
				error.cause,
				RuntimeCause::Value(ValueError::Index { index: n, length: l })
					if (n, l) == (index, length)
			));
			expect_eq!(*error.span.or_fail()?, occurrence(text, "check")?);
			expect_eq!(error.context.len(), 1);
			expect_eq!(error.completed_resets, 0);
		}
	}
	for result in runs(text, &[("i", 0), ("j", 1), ("k", 2)])? {
		let error = result.err().or_fail()?;
		expect_true!(matches!(error.cause, RuntimeCause::Alias));
		expect_eq!(*error.span.or_fail()?, occurrence(text, "check")?);
		expect_eq!(error.completed_resets, 0);
	}
	Ok(())
}

#[gtest]
fn power_overflow_precedes_bounds_and_expansion_limit_precedes_alias() -> Result<()> {
	use crate::semantic::builder::{Int, Modifier};
	let mut b = Builder::new()?;
	let n = b.input::<Int<64>>("n")?;
	let index = b.input::<Int<64>>("index")?;
	let q = b.qubit("q", 2)?;
	let power = Modifier::Power(b.read(&n)?);
	b.gate_with_modifiers(
		GateKind::Cx,
		&[],
		&[
			b.index(&q, &b.integer::<64>(0)?)?,
			b.index(&q, &b.read(&index)?)?,
		],
		&[power.clone(), power],
	)?;
	let program = crate::vm::reference::comparison(b.finish(CompileLimits::default())?)?;
	let defaults = InterpreterLimits::default();
	let mut alias_seen = false;
	for (n, index) in [(i128::from(i64::MAX), 2), (2, 0)] {
		let mut inputs = RunInputs::default();
		for (name, value) in [("n", n), ("index", index)] {
			inputs.insert(
				name,
				ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, value)?),
			)?;
		}
		for steps in 0..=32 {
			let [reference, direct, replay] =
				execute(&program, &inputs, InterpreterLimits { steps, ..defaults })?;
			let expected = reference.err().or_fail()?;
			let alias = matches!(expected.cause, RuntimeCause::Alias);
			alias_seen |= alias;
			verify_true!(
				(alias && index == 0) || matches!(expected.cause, RuntimeCause::StepLimit)
			)?;
			for run in [direct, replay] {
				let failure = run.err().or_fail()?;
				verify_eq!(failure.span, expected.span)?;
				verify_eq!(failure.context.len(), expected.context.len())?;
				if alias {
					verify_true!(matches!(failure.cause, RuntimeCause::Alias))?;
				} else {
					verify_true!(matches!(failure.cause, RuntimeCause::StepLimit))?;
				}
			}
		}
	}
	verify_true!(alias_seen)
}
