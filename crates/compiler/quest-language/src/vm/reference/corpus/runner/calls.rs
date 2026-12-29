//! Source call contracts at the backend, including requests before a failure.
//! As in the full corpus, only successful runs expose their amplitudes.
use super::super::{C, Vector, import, vector::Effect};
use super::{Execution, compare};
use crate::{
	GateKind, SourceId, SourceSpan,
	classical::{FloatWidth, ScalarValue, ValueError, Width},
	vm::{
		ClassicalValue, GateRequest, Interpreter, InterpreterLimits, QuantumBackend, RunInputs,
		RuntimeCause, prepare_dispatch, reference,
	},
};
use googletest::{Result, prelude::*};
use std::io;

const NESTED: &str = include_str!("nested_call.qasm");

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
	gate: GateKind,
	targets: Vec<usize>,
	controls: Vec<(usize, bool)>,
	inverse: bool,
}

impl Request {
	fn initial_h() -> Self {
		Self {
			gate: GateKind::H,
			targets: vec![0],
			controls: vec![],
			inverse: false,
		}
	}
}

#[derive(Clone)]
struct Trace {
	vector: Vector,
	gates: Vec<Request>,
}

impl QuantumBackend for Trace {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.gates.push(Request {
			gate: request.gate,
			targets: request.targets.to_vec(),
			controls: request
				.controls
				.iter()
				.map(|c| (c.qubit, c.positive))
				.collect(),
			inverse: request.inverse,
		});
		self.vector.apply_gate(request)
	}
	fn measure(&mut self, wire: usize) -> io::Result<bool> {
		self.vector.measure(wire)
	}
	fn reset(&mut self, wire: usize) -> io::Result<()> {
		self.vector.reset(wire)
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

struct Program {
	original: reference::Comparison,
	checked: crate::ssa::VerifiedRoutineProgram,
}

fn program(name: &str, source: &str) -> Result<Program> {
	let module = import(name, source)?.into_typed();
	let checked =
		crate::semantic::linked(module.syntax(), crate::semantic::CompileLimits::default())?;
	Ok(Program {
		original: reference::comparison(module)?,
		checked,
	})
}

// Compare the public paths with a fresh lowering, then check the common
// observation against a worked example. Preparation has its own budget.
fn observe(
	program: &Program,
	inputs: &RunInputs,
	limits: InterpreterLimits,
	vector: Vector,
) -> Result<(Execution, Trace)> {
	let initial = Trace {
		vector,
		gates: Vec::new(),
	};
	let mut old = initial.clone();
	let expected = reference::run(&program.original.draft, &mut old, inputs, &[], limits);
	let mut direct = initial.clone();
	let run = crate::vm::direct::run(
		program.checked.runnable().or_fail()?,
		&mut direct,
		inputs,
		limits,
	);
	compare((&expected, &old.vector), (&run, &direct.vector))?;
	verify_eq!(direct.gates, old.gates)?;
	let checked = &program.original.checked;
	let dispatch = prepare_dispatch(checked, &[], InterpreterLimits::default())?;
	let vm = Interpreter::new(limits);
	for prepared in [false, true] {
		let mut trace = initial.clone();
		let run = if prepared {
			vm.run_prepared(checked, &dispatch, &mut trace, inputs, &[])
		} else {
			vm.run(checked, &mut trace, inputs, &[])
		};
		compare((&expected, &old.vector), (&run, &trace.vector))?;
		verify_eq!(trace.gates, old.gates)?;
	}
	Ok((expected, old))
}

fn nested(theta: f64, count: i128, seed: u64) -> Result<(Execution, Trace)> {
	let program = program("nested call", NESTED)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"theta",
		ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
	)?;
	inputs.insert(
		"count",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, count)?),
	)?;
	observe(
		&program,
		&inputs,
		InterpreterLimits::default(),
		Vector::new(3, 0, seed),
	)
}

fn location(text: &str, token: &str) -> Result<SourceSpan> {
	let start = text.find(token).or_fail()?;
	Ok(SourceSpan::location(
		SourceId::new(1),
		start..start.checked_add(token.len()).or_fail()?,
	)?)
}

#[gtest]
fn nested_arithmetic_fails_before_any_request_from_the_signed_broadcast() -> Result<()> {
	// Zero fails twice. The division in inner must win over the square
	// root in outer even for the inactive control and zero repetitions.
	for (theta, cause, token, depth) in [
		(0.0, ValueError::DivisionByZero, "pi", 3),
		(0.5, ValueError::NonFinite, "sqrt", 2),
	] {
		for count in [0, 1] {
			for (seed, coin) in [(0, false), (3, true)] {
				let (result, trace) = nested(theta, count, seed)?;
				let error = result.err().or_fail()?;
				verify_true!(matches!(error.cause, RuntimeCause::Value(ref v) if *v == cause))?;
				verify_eq!(*error.span.or_fail()?, location(NESTED, token)?)?;
				verify_eq!(error.context.len(), depth)?;
				verify_eq!(error.block, error.context.last().map(|frame| frame.block))?;
				verify_true!(error.instruction.is_some())?;
				verify_eq!(
					(error.completed_measurements, error.completed_resets),
					(1, 1)
				)?;
				verify_eq!(
					trace.vector.effects,
					[Effect::Measure(0, coin), Effect::Reset(1, false)]
				)?;
				verify_eq!(trace.gates, [Request::initial_h()])?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn successful_signed_broadcast_keeps_seeded_outputs_and_phase() -> Result<()> {
	use GateKind::{H, Rx, Rz, X};
	// At theta = 1 each active lane maps |0> to -i|+>. Seed 0 measures
	// 1 then 0 after the flag and reset draws. Seed 3 disables both lanes.
	for (count, seed, coin, sample, phase) in [
		(1, 0, false, "01", C::new(-1.0, 0.0)),
		(1, 3, true, "00", C::ONE),
		(0, 0, false, "00", C::ONE),
	] {
		let (result, trace) = nested(1.0, count, seed)?;
		let output = result?;
		verify_eq!(
			(output.completed_measurements, output.completed_resets),
			(3, 3)
		)?;
		for (name, bits) in [("coin", if coin { "1" } else { "0" }), ("sample", sample)] {
			verify_eq!(
				output.outputs.get(name),
				Some(&ClassicalValue::Scalar(ScalarValue::bitstring(bits)?))
			)?;
		}
		trace.vector.check(&[(u64::from(coin), phase)])?;
		let mut expected = vec![Request::initial_h()];
		if count != 0 {
			for target in [1, 2] {
				for gate in [X, H, Rz, Rx] {
					expected.push(Request {
						gate,
						targets: vec![target],
						controls: vec![(0, false)],
						inverse: false,
					});
				}
			}
		}
		verify_eq!(trace.gates, expected)?;
	}
	Ok(())
}

#[gtest]
fn counted_broadcasts_preserve_conditional_phase_and_distinguish_lane_order() -> Result<()> {
	use GateKind::{Cx, GlobalPhase};
	let source = include_str!("counted.qasm");
	let program = program("counted", source)?;
	// When q[0] is clear each pulse contributes pi/4 on each lane.
	// Exactly one of the pulse and the final builtin flips both targets
	// if either source bit is set. Two repetitions undo both flips.
	for (count, phase, flip) in [
		(-2, -C::ONE, false),
		(-1, C::I, true),
		(0, C::ONE, false),
		(1, -C::I, true),
		(2, -C::ONE, false),
	] {
		let mut inputs = RunInputs::default();
		for (name, value) in [("count", count), ("i", 0), ("j", 1)] {
			inputs.insert(
				name,
				ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, value)?),
			)?;
		}
		for input in 0..16 {
			let (run, trace) = observe(
				&program,
				&inputs,
				InterpreterLimits::default(),
				Vector::new(4, input, 0),
			)?;
			run?;
			let output = if flip && input & 3 != 0 {
				input ^ 0b1100
			} else {
				input
			};
			trace
				.vector
				.check(&[(output, if input & 1 == 0 { phase } else { C::ONE })])?;
			if count == 2 {
				let actual = trace
					.gates
					.iter()
					.map(|g| (g.gate, g.targets.first().copied(), g.inverse))
					.collect::<Vec<_>>();
				verify_eq!(
					actual,
					[
						(GlobalPhase, None, true),
						(Cx, Some(3), true),
						(GlobalPhase, None, true),
						(Cx, Some(2), true),
						(GlobalPhase, None, true),
						(Cx, Some(3), true),
						(GlobalPhase, None, true),
						(Cx, Some(2), true),
						(Cx, Some(2), false),
						(Cx, Some(3), false),
						(Cx, Some(2), false),
						(Cx, Some(3), false),
					]
				)?;
			}
		}
	}
	Ok(())
}

const REPEATED: &str = include_str!("repeated_adjoint.qasm");

#[gtest]
fn one_missing_replay_step_refuses_the_whole_call() -> Result<()> {
	let program = program("repeat", REPEATED)?;
	// Seven caller steps, twelve for each lane and eighteen dispatches.
	// The caller's terminator needs one more step after the last request.
	for steps in [50, 49, 48] {
		let (run, trace) = observe(
			&program,
			&RunInputs::default(),
			InterpreterLimits {
				steps,
				..InterpreterLimits::default()
			},
			Vector::new(4, 1, 0),
		)?;
		if steps == 50 {
			verify_eq!(run?.steps, 50)?;
		} else {
			let error = run.err().or_fail()?;
			verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
			verify_eq!(error.context.len(), 1)?;
			verify_eq!(
				(error.completed_measurements, error.completed_resets),
				(0, 0)
			)?;
			if steps == 48 {
				verify_eq!(*error.span.or_fail()?, location(REPEATED, "inv")?)?;
				verify_true!(error.instruction.is_some())?;
			} else {
				verify_true!(error.span.is_none() && error.instruction.is_none())?;
			}
		}
		verify_eq!(trace.gates.len(), if steps == 48 { 0 } else { 18 })?;
	}
	Ok(())
}

#[gtest]
fn adjoint_reverses_both_lanes_and_gates_and_controls_the_phase() -> Result<()> {
	use GateKind::{GlobalPhase, S, X};
	let program = program("repeat", REPEATED)?;
	let mut expected = Vec::new();
	for _ in 0..3 {
		for target in [2, 1] {
			for (gate, targets) in [(S, vec![target]), (X, vec![target]), (GlobalPhase, vec![])] {
				expected.push(Request {
					gate,
					targets,
					controls: vec![(3, false), (0, true)],
					inverse: true,
				});
			}
		}
	}

	// On one lane (X S†)^2 = -i I. Three rounds on both lanes give
	// (-i)^2 exp(-6 i pi/4) = -i, then an extra -i per set data bit.
	// Only columns with wire 3 clear and wire 0 set are active.
	for input in 0..16 {
		let (run, trace) = observe(
			&program,
			&RunInputs::default(),
			InterpreterLimits::default(),
			Vector::new(4, input, 0),
		)?;
		run?;
		verify_eq!(trace.gates, expected)?;
		let column = match input {
			1 => (7, C::new(0.0, -1.0)),
			3 => (5, C::new(-1.0, 0.0)),
			5 => (3, C::new(-1.0, 0.0)),
			7 => (1, C::new(0.0, 1.0)),
			_ => (input, C::ONE),
		};
		trace
			.vector
			.check(&[column])
			.with_failure_message(|| format!("input {input}"))?;
	}
	Ok(())
}

#[gtest]
fn nested_phases_distinguish_both_sign_orders_and_both_angle_bindings() -> Result<()> {
	use std::f64::consts::FRAC_PI_8;
	let text = include_str!("static_phase.qasm");
	let program = program("nested phases", text)?;
	// On q0=1,q3=0 the first binding gives -(pi/2) + pi/8 per twist,
	// repeated three times backwards. With the signs reversed the second
	// binding gives pi/8 per twist, three times forwards. The extra phase
	// of one radian applies only on q1=0,q2=1, where CX is inactive.
	for input in 0..16 {
		let (run, trace) = observe(
			&program,
			&RunInputs::default(),
			InterpreterLimits::default(),
			Vector::new(4, input, 0),
		)?;
		run?;
		let extra = if input & 6 == 4 { 3.0 } else { 0.0 };
		let flipped = if input & 2 == 2 { input ^ 4 } else { input };
		let (output, angle) = match input & 9 {
			1 => (flipped, 9.0_f64.mul_add(FRAC_PI_8, -extra)),
			8 => (flipped, 3.0_f64.mul_add(FRAC_PI_8, extra)),
			_ => (input, 0.0),
		};
		trace
			.vector
			.check(&[(output, C::from_polar(1.0, angle))])
			.with_failure_message(|| format!("input {input}"))?;
	}
	Ok(())
}

#[gtest]
fn final_shared_path_matches_the_source_failure_and_step_boundary() -> Result<()> {
	let source = include_str!("shared.qasm");
	let program = program("shared", source)?;
	for steps in [37_873, 37_874] {
		let limits = InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		};
		let (run, trace) = observe(
			&program,
			&RunInputs::default(),
			limits,
			Vector::new(2, 0, 0),
		)?;
		let error = run.err().or_fail()?;
		verify_true!(matches!(
			(steps, &error.cause),
			(37_873, RuntimeCause::StepLimit)
				| (37_874, RuntimeCause::Value(ValueError::DivisionByZero))
		))
		.with_failure_message(|| format!("{error:?}"))?;
		verify_eq!(error.context.len(), 12)?;
		verify_eq!(
			error.span.or_fail()?.range().start,
			source.find("1.0 /").or_fail()?
		)?;
		verify_that!(trace.gates, is_empty())?;
	}
	Ok(())
}

#[gtest]
fn changing_inputs_on_one_snapshot_preserves_nested_progress_at_any_step() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let program = program("changing bindings", NESTED)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	verify_gt!(runner.config().cases, 0)?;
	let cases = (-3_i128..=3, -1_i32..=8, 0_u64..=6, 1_usize..=128);
	runner
		.run(&cases, |(count, theta, seed, steps)| {
			let case = || -> Result<()> {
				let mut inputs = RunInputs::default();
				inputs.insert(
					"theta",
					ClassicalValue::Scalar(ScalarValue::floating(
						FloatWidth::F64,
						f64::from(theta) * 0.5,
					)?),
				)?;
				inputs.insert(
					"count",
					ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, count)?),
				)?;
				observe(
					&program,
					&inputs,
					InterpreterLimits {
						steps,
						..InterpreterLimits::default()
					},
					Vector::new(3, 0, seed),
				)
				.map(|_| ())
			};
			case().map_err(|error| TestCaseError::fail(error.to_string()))
		})
		.map_err(|error| io::Error::other(error.to_string()))?;
	Ok(())
}

#[gtest]
fn gate_barrier_keeps_the_original_dispatch_charge_and_diagnostic() -> Result<()> {
	let program = program("fence", "gate fenced a { barrier a; } qubit q; fenced q;")?;
	for steps in [7, 8] {
		let (run, trace) = observe(
			&program,
			&RunInputs::default(),
			InterpreterLimits {
				steps,
				..InterpreterLimits::default()
			},
			Vector::new(1, 0, 0),
		)?;
		verify_that!(trace.gates, is_empty())?;
		verify_true!(matches!(
			(steps, run.err().or_fail()?.cause),
			(7, RuntimeCause::StepLimit)
				| (
					8,
					RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
				)
		))?;
	}
	Ok(())
}

#[gtest]
fn closed_adjoint_preserves_each_column_and_source_steps() -> Result<()> {
	let program = program("closed adjoint", REPEATED)?;
	let limits = InterpreterLimits {
		steps: 50,
		..InterpreterLimits::default()
	};
	let dispatch = crate::vm::direct::prepared::prepare_dispatch(
		program.checked.runnable().or_fail()?,
		limits,
	)?;
	let mut closed = dispatch.close(limits, usize::MAX, Trace::MATRIX, |_| {})?;
	verify_eq!(closed.output().steps, 50)?;
	for basis in 0..16 {
		let mut actual = Trace {
			vector: Vector::new(4, basis, 0),
			gates: Vec::new(),
		};
		let mut expected = actual.clone();
		let answer = reference::run(
			&program.original.draft,
			&mut expected,
			&RunInputs::default(),
			&[],
			limits,
		);
		closed.replay(&mut actual)?;
		verify_eq!(actual.gates.len(), 18)?;
		verify_eq!(actual.gates, expected.gates)?;
		compare(
			(&answer, &expected.vector),
			(&Ok(closed.output().clone()), &actual.vector),
		)?;
	}
	Ok(())
}

#[gtest]
fn closed_admission_keeps_the_first_source_failure_and_context() -> Result<()> {
	for (text, cutoffs) in [
		(REPEATED, &[48, 49][..]),
		("gate fenced a { barrier a; } qubit q; fenced q;", &[7, 8]),
		(include_str!("shared.qasm"), &[37_873, 37_874]),
		(
			"gate late(t) a { rz(1.0/t) a; } qubit q; x q; pow(0) @ late(0.0) q;",
			&[1_000],
		),
	] {
		let program = program("closed source", text)?;
		let dispatch = crate::vm::direct::prepared::prepare_dispatch(
			program.checked.runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		for &steps in cutoffs {
			let limits = InterpreterLimits {
				steps,
				..Default::default()
			};
			let mut vector = Vector::new(4, 0, 0);
			let old = reference::run(
				&program.original.draft,
				&mut vector,
				&RunInputs::default(),
				&[],
				limits,
			)
			.err()
			.or_fail()?;
			let mut observations = 0usize;
			let new = dispatch
				.close(limits, usize::MAX, Trace::MATRIX, |_| {
					observations = observations.saturating_add(1);
				})
				.err()
				.or_fail()?;
			verify_eq!(observations, 0)?;
			verify_eq!(new.cause.to_string(), old.cause.to_string())?;
			verify_eq!(
				(new.span, new.completed_measurements, new.completed_resets),
				(old.span, 0, 0)
			)?;
			verify_eq!(new.instruction.is_some(), old.instruction.is_some())?;
			let context = |items: &[crate::vm::RuntimeContext]| {
				items
					.iter()
					.map(|x| (x.region.index(), x.block.index()))
					.collect::<Vec<_>>()
			};
			verify_eq!(context(&new.context), context(&old.context))?;
		}
	}
	Ok(())
}

// H and XH agree on |0> and differ on |1>. A superposed control
// exposes that relative sign, even in the presence of a global phase.
#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Negation of a finite coefficient with modulus one half"
)]
fn closed_preparations_keep_both_columns_under_control_and_adjoint() -> Result<()> {
	use std::f64::consts::FRAC_1_SQRT_2;
	let limits = InterpreterLimits::default();
	for append_x in [false, true] {
		for inverse in [false, true] {
			for positive in [false, true] {
				let x = if append_x { "x a;" } else { "" };
				let adj = if inverse { "inv @" } else { "" };
				let ctrl = if positive { "ctrl" } else { "negctrl" };
				let text = format!(
					"gate pulse a {{ gphase(0.375); h a; {x} }} qubit[2] q; {adj} {ctrl} @ pulse q[1], q[0];"
				);
				let example = program("coherent preparation", &text)?;
				let dispatch = crate::vm::direct::prepared::prepare_dispatch(
					example.checked.runnable().or_fail()?,
					limits,
				)?;
				let mut closed = dispatch.close(limits, usize::MAX, Vector::MATRIX, |_| {})?;
				let phase = C::from_polar(0.5, if inverse { -0.375 } else { 0.375 });
				let on = u64::from(positive) << 1;
				for target in 0..2 {
					let mut initial = Vector::new(2, target, 0);
					initial.state = vec![
						(target, FRAC_1_SQRT_2.into()),
						(target | 2, FRAC_1_SQRT_2.into()),
					];
					closed.replay(&mut initial)?;
					let column = target ^ u64::from(append_x && inverse);
					let first = on | u64::from(append_x && !inverse);
					initial.check(&[
						((on ^ 2) | target, FRAC_1_SQRT_2.into()),
						(first, phase),
						(first ^ 1, if column == 1 { -phase } else { phase }),
					])?;
				}
				for basis in 0..4 {
					let mut actual = Vector::new(2, basis, 0);
					let mut expected = actual.clone();
					let answer = reference::run(
						&example.original.draft,
						&mut expected,
						&RunInputs::default(),
						&[],
						limits,
					);
					closed.replay(&mut actual)?;
					compare(
						(&answer, &expected),
						(&Ok(closed.output().clone()), &actual),
					)?;
				}
			}
		}
	}
	Ok(())
}
