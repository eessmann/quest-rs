//! Pass contracts on checked source, including the actual execution requests.
mod windows;
use super::Exact;
use crate::{
	OptimizerSnapshot::Structured,
	PassClaim, StructuredQuantumOptions,
	structured::source::{Invocation, Template},
};
use googletest::prelude::*;
use quest_language::semantic::CompileLimits;
use quest_language::{
	SourceId, SourceMap, SourceSnapshot,
	ssa::Captures,
	syntax,
	vm::{
		InterpreterLimits, RunInputs,
		direct::{self, prepared::prepare_dispatch},
	},
};
use quest_math::{Gate, Limits, Operation, Sequence, verify_exact};

fn compile(text: &str) -> Result<Invocation> {
	let source = SourceSnapshot::new(SourceId::new(1), "quantum.qasm", text);
	let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	Ok(template.bind(&Captures::default(), &[])?)
}

fn replay(caller: &Invocation, inputs: &RunInputs, expected: &Sequence) -> Result<()> {
	let limits = InterpreterLimits::default();
	let entry = caller.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, limits)?;
	let mut first = Exact::default();
	let mut second = Exact::default();
	let result = direct::run(entry, &mut first, inputs, limits)?;
	verify_eq!(
		direct::run_prepared(entry, &dispatch, &mut second, inputs, limits)?,
		result
	)?;
	verify_eq!(first.0, second.0)?;
	verify_exact(
		&Sequence {
			qubits: expected.qubits,
			operations: first.0,
		},
		expected,
		Limits::default(),
	)?;
	Ok(())
}

#[gtest]
fn one_exact_claim_covers_control_flow_and_the_shared_definition() -> Result<()> {
	use quest_language::qasm::{ExportLimits, export_syntax};
	let original = compile("gate step a { x a; x a; t a; } qubit q; h q; h q; pow(2) @ step q;")?;
	let (after, report) = original.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(
		(
			report.before_gates,
			report.after_gates,
			report.inverse_pairs
		),
		(5, 1, 2)
	)?;
	verify_eq!(report.claim().kind(), PassClaim::ExactAlgebra)?;
	verify_eq!(
		report.claim().input(),
		Structured(original.verified().snapshot())
	)?;
	verify_eq!(
		report.claim().output(),
		Structured(after.verified().snapshot())
	)?;
	verify_ne!(original.verified().snapshot(), after.verified().snapshot())?;
	verify_eq!(
		after.original().verified().snapshot(),
		original.verified().snapshot()
	)?;
	verify_eq!(
		export_syntax(original.syntax(), ExportLimits::default())?,
		export_syntax(after.syntax(), ExportLimits::default())?
	)?;
	verify_eq!(report.rewrites.len(), 2)?;
	let expected = Sequence {
		qubits: 1,
		operations: vec![Operation {
			gate: Gate::S,
			targets: vec![0],
			controls: vec![],
		}],
	};
	for invocation in [&original, &after] {
		replay(invocation, &RunInputs::default(), &expected)?;
	}
	Ok(())
}

#[gtest]
fn scalar_word_replays_exactly_under_signed_controls_and_signed_powers() -> Result<()> {
	use crate::classical::fixtures::integer;
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	use quest_math::Control;
	// Each X T X T contributes one omega, so nine copies leave one.
	let source = compile(
		"gate phaseword a {
        x a; t a; x a; t a; x a; t a; x a; t a; x a; t a; x a; t a;
        x a; t a; x a; t a; x a; t a; x a; t a; x a; t a; x a; t a;
        x a; t a; x a; t a; x a; t a; x a; t a; x a; t a; x a; t a;
    }
    gate child a,b { negctrl @ phaseword a,b; }
    qubit[3] q; input int n; input int i; ctrl @ pow(n) @ child q[2],q[i],q[1-i];",
	)?;
	let (after, report) = source.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(
		(
			report.before_gates,
			report.after_gates,
			report.resynthesized_windows
		),
		(36, 6, 1)
	)?;
	verify_eq!(report.rewrites.first().or_fail()?.outputs.len(), 6)?;
	let check = |(n, i): (i128, i128)| -> Result<()> {
		let mut inputs = RunInputs::default();
		inputs.insert("n", integer(n)?)?;
		inputs.insert("i", integer(i)?)?;
		let expected = Sequence {
			qubits: 3,
			operations: vec![
				Operation {
					gate: Gate::W,
					targets: vec![],
					controls: vec![
						Control {
							qubit: 2,
							positive: true
						},
						Control {
							qubit: usize::try_from(i)?,
							positive: false
						}
					]
				};
				usize::try_from(n.rem_euclid(8))?
			],
		};
		replay(&source, &inputs, &expected)?;
		replay(&after, &inputs, &expected)
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Default::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	check((-1, 0))?;
	check((0, 1))?;
	runner.run(&(-11i128..=11, 0i128..=1), |case| {
		check(case).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn exclusive_endpoints_report_once_and_a_failed_retry_keeps_the_owner_and_dispatch() -> Result<()> {
	let original = compile("qubit q; x q; x q; h q; if(true) {} h q; t q;")?;
	let limits = StructuredQuantumOptions::default();
	let (edited, report) = original.optimize_quantum(limits)?;
	verify_eq!(
		(
			report.before_gates,
			report.after_gates,
			report.inverse_pairs
		),
		(5, 1, 2)
	)?;
	let [change] = report.rewrites.as_slice() else {
		return fail!("one joined pair");
	};
	let [first, _, left, right] = change.inputs.as_slice() else {
		return fail!("two local windows");
	};
	verify_eq!(first.block, left.block)?;
	verify_ne!(left.block, right.block)?;
	verify_true!(change.outputs.is_empty())?;
	let run = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let original_entry = original.verified().runnable().or_fail()?;
	let entry = edited.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(original_entry, run)?;
	let mut trace = Exact::default();
	verify_true!(direct::run_prepared(entry, &dispatch, &mut trace, &inputs, run).is_err())?;
	verify_true!(trace.0.is_empty())?;
	let endpoint = report.claim().output();
	for caller in [&original, &edited] {
		let (_, summary) = caller.optimize_quantum(limits)?;
		let work = summary.work;
		let apply = |work, storage_bytes| {
			caller.optimize_quantum(StructuredQuantumOptions {
				storage_bytes,
				work,
				..limits
			})
		};
		let mut lo = 0usize;
		let mut hi = limits.storage_bytes;
		while hi.saturating_sub(lo) > 1 {
			let mid = lo.midpoint(hi);
			if apply(work, mid).is_ok() {
				hi = mid;
			} else {
				lo = mid;
			}
		}
		apply(work, hi)?;
		verify_true!(apply(work, lo).is_err())?;
		verify_true!(apply(work.saturating_sub(1), hi).is_err())?;
		let short = CompileLimits {
			blocks: 0,
			..limits.compile
		};
		verify_true!(
			caller
				.optimize_quantum(StructuredQuantumOptions {
					compile: short,
					..limits
				})
				.is_err()
		)?;
	}
	verify_eq!(endpoint, Structured(edited.verified().snapshot()))?;
	verify_eq!(
		report.claim().input(),
		Structured(original.verified().snapshot())
	)?;
	direct::run_prepared(original_entry, &dispatch, &mut trace, &inputs, run)?;
	verify_eq!(trace.0.len(), 5)?;
	replay(
		&edited,
		&inputs,
		&Sequence {
			qubits: 1,
			operations: vec![Operation {
				gate: Gate::T,
				targets: vec![0],
				controls: vec![],
			}],
		},
	)
}

#[gtest]
fn source_less_imports_remain_opaque_between_editable_pairs() -> Result<()> {
	use quest_language::{
		GateKind, Routine, Unitary,
		quantum::{Gate as Op, QuantumRegionBuilder},
		semantic::builder::{Builder, imports::GateImports},
	};
	let limits = CompileLimits::default();
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	let wire = [finite.qubit(0)?];
	for _ in 0..2 {
		finite.gate(Op::H, &wire, &[])?;
	}
	let imported = Routine::<Unitary>::from_region(&finite.finish()?, limits)?;
	let mut builder = Builder::new()?;
	let gate = builder.import_gate("opaque", imported)?;
	let q = [builder.qubit("q", 1)?];
	for _ in 0..2 {
		builder.gate(GateKind::X, &[], &q)?;
	}
	builder.call_gate(&gate, &[], &q, &[])?;
	for _ in 0..2 {
		builder.gate(GateKind::S, &[], &q)?;
	}
	let original = Invocation::structured(
		builder,
		&Captures::default(),
		SourceMap::default(),
		vec![],
		limits,
	)?;
	let (after, report) = original.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(
		(
			report.before_gates,
			report.after_gates,
			report.inverse_pairs
		),
		(4, 1, 1)
	)?;
	let expected = Sequence {
		qubits: 1,
		operations: vec![Operation {
			gate: Gate::Z,
			targets: vec![0],
			controls: vec![],
		}],
	};
	for caller in [&original, &after] {
		replay(caller, &RunInputs::default(), &expected)?;
	}
	let mut trace = Exact::default();
	direct::run(
		after.verified().runnable().or_fail()?,
		&mut trace,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(
		trace.0.iter().map(|op| op.gate).collect::<Vec<_>>(),
		[Gate::H, Gate::H, Gate::Z]
	)
}

#[gtest]
fn edited_shared_leaf_fails_in_the_last_binding_before_any_gate() -> Result<()> {
	use crate::classical::fixtures::Recorder;
	use quest_language::{
		classical::{FloatWidth, ScalarValue, ValueError},
		vm::{ClassicalValue, RuntimeCause},
	};
	let before = compile(
		"gate leaf(t) a { h a; h a; rz(1.0/t) a; } gate both(t) a,b { leaf(t) a; leaf(t-1.0) b; }
    input float theta; qubit a; qubit b; bit m=measure a; reset a; inv @ both(theta) a,b;",
	)?;
	let (after, report) = before.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(report.inverse_pairs, 1)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"theta",
		ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, 1.0)?),
	)?;
	let limits = InterpreterLimits::default();
	let mut location = None;
	for caller in [&before, &after] {
		let entry = caller.verified().runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, limits)?;
		let mut trace = Recorder::default();
		for error in [
			direct::run(entry, &mut trace, &inputs, limits).unwrap_err(),
			direct::run_prepared(entry, &dispatch, &mut trace, &inputs, limits).unwrap_err(),
		] {
			verify_true!(matches!(
				error.cause,
				RuntimeCause::Value(ValueError::DivisionByZero)
			))?;
			verify_eq!(
				(error.completed_measurements, error.completed_resets),
				(1, 1)
			)?;
			verify_eq!(error.context.len(), 3)?;
			let span = *error.span.or_fail()?;
			verify_eq!(caller.sources().slice(span)?, "1.0")?;
			let key = (span, error.context);
			verify_eq!(*location.get_or_insert_with(|| key.clone()), key)?;
		}
		verify_true!(trace.0.is_empty())?;
	}
	Ok(())
}

#[gtest]
fn cnot_replay_in_a_procedure_loop_reuses_the_edited_definition() -> Result<()> {
	let source = compile(
		"gate reduce a,b,c { cx a,b; cx b,c; cx a,b; cx b,c; }
    def turn(qubit a,qubit b,qubit c) { reduce a,b,c; }
    qubit[3] q; output int n=0; while(n<3){ turn(q[2],q[1],q[0]); n+=1; }",
	)?;
	let (after, report) = source.optimize_quantum(StructuredQuantumOptions {
		parity: false,
		..Default::default()
	})?;
	verify_eq!(report.claim().kind(), PassClaim::ExactReplayed)?;
	verify_eq!((report.before_gates, report.after_gates), (4, 1))?;
	verify_eq!(report.rewrites.first().or_fail()?.outputs.len(), 2)?;
	let expected = Sequence {
		qubits: 3,
		operations: vec![
			Operation {
				gate: Gate::Cx,
				targets: vec![2, 0],
				controls: vec![]
			};
			3
		],
	};
	for caller in [&source, &after] {
		let inputs = RunInputs::default();
		replay(caller, &inputs, &expected)?;
		let run = direct::run(
			caller.verified().runnable().or_fail()?,
			&mut Exact::default(),
			&inputs,
			InterpreterLimits::default(),
		)?;
		verify_eq!(
			run.outputs.get("n"),
			Some(&crate::classical::fixtures::integer(3)?)
		)?;
	}
	Ok(())
}

#[gtest]
fn an_unreachable_edit_keeps_the_original_barrier_failure_at_step_eight() -> Result<()> {
	use crate::classical::fixtures::Recorder;
	use quest_language::vm::RuntimeCause;
	let source =
		compile("gate unused a { h a; h a; } gate stop a { barrier a; } qubit q; stop q;")?;
	let (after, report) = source.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(report.inverse_pairs, 1)?;
	for caller in [&source, &after] {
		let entry = caller.verified().runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
		let mut recorder = Recorder::default();
		for steps in [7, 8] {
			let limits = InterpreterLimits {
				steps,
				..Default::default()
			};
			let inputs = RunInputs::default();
			for error in [
				direct::run(entry, &mut recorder, &inputs, limits).unwrap_err(),
				direct::run_prepared(entry, &dispatch, &mut recorder, &inputs, limits).unwrap_err(),
			] {
				verify_true!(matches!(
					(steps, error.cause),
					(7, RuntimeCause::StepLimit)
						| (
							8,
							RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
						)
				))?;
				if steps == 8 {
					verify_eq!(caller.sources().slice(*error.span.or_fail()?)?, "barrier")?;
				}
			}
		}
		verify_true!(recorder.0.is_empty())?;
	}
	Ok(())
}
