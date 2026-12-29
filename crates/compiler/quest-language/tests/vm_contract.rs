use googletest::prelude::*;
use quest_language::{
	GateKind, SourceId, SourceSnapshot,
	classical::{FloatWidth, ScalarValue, Width},
	semantic::{CompileLimits, admit},
	syntax::parse_source,
	vm::{
		ClassicalValue, DispatchId, GateRequest, Interpreter, InterpreterLimits, QuantumBackend,
		RunInputs, RuntimeCause, prepare_dispatch,
	},
};

fn compile(text: &str) -> Result<quest_language::ssa::VerifiedProgram> {
	let source = SourceSnapshot::new(SourceId::new(41), "vm", text);
	Ok(admit(parse_source(&source)?, CompileLimits::default())?.into_ssa()?)
}

#[gtest]
fn output_map_storage_is_admitted_before_quantum_mutation() -> Result<()> {
	let name = "a".repeat(1024);
	let program = compile(&format!("qubit q; h q; output bool {name}=true;"))?;
	let mut backend = RecordingBackend::default();
	let result = Interpreter::new(InterpreterLimits {
		storage_bytes: 1024,
		call_frames: 1,
		..InterpreterLimits::default()
	})
	.run(&program, &mut backend, &RunInputs::default(), &[]);
	expect_true!(matches!(result, Err(error) if matches!(error.cause, RuntimeCause::StorageLimit)));
	expect_true!(backend.gates.is_empty());
	Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedGate {
	gate: GateKind,
	parameters: Vec<u64>,
	targets: Vec<usize>,
	controls: Vec<(usize, bool)>,
	inverse: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("recording backend failure")]
struct BackendError;

#[derive(Default)]
struct RecordingBackend {
	gates: Vec<RecordedGate>,
	prepared: Vec<(DispatchId, [usize; 3])>,
	measurements: Vec<bool>,
	resets: Vec<usize>,
	barriers: Vec<Vec<usize>>,
	fail_after: Option<usize>,
	fail_measurement: Option<usize>,
	fail_reset: Option<usize>,
}

// Compare identity while the publication is alive. All three slices are
// nonempty for a controlled rotation, so equal values alone cannot pass.
fn operand_addresses(request: GateRequest<'_>) -> [usize; 3] {
	[
		request.parameters.as_ptr().addr(),
		request.targets.as_ptr().addr(),
		request.controls.as_ptr().addr(),
	]
}

impl QuantumBackend for RecordingBackend {
	type Error = BackendError;

	fn apply_prepared_gate(
		&mut self,
		id: DispatchId,
		request: GateRequest<'_>,
	) -> std::result::Result<(), Self::Error> {
		self.apply_gate(request)?;
		self.prepared.push((id, operand_addresses(request)));
		Ok(())
	}

	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::result::Result<(), Self::Error> {
		if self.fail_after == Some(self.gates.len()) {
			return Err(BackendError);
		}
		self.gates.push(RecordedGate {
			gate: request.gate,
			parameters: request
				.parameters
				.iter()
				.map(|value| value.to_bits())
				.collect(),
			targets: request.targets.to_vec(),
			controls: request
				.controls
				.iter()
				.map(|control| (control.qubit, control.positive))
				.collect(),
			inverse: request.inverse,
		});
		Ok(())
	}

	fn measure(&mut self, qubit: usize) -> std::result::Result<bool, Self::Error> {
		if self.fail_measurement == Some(qubit) {
			return Err(BackendError);
		}
		Ok(if self.measurements.is_empty() {
			false
		} else {
			self.measurements.remove(0)
		})
	}

	fn reset(&mut self, qubit: usize) -> std::result::Result<(), Self::Error> {
		if self.fail_reset == Some(qubit) {
			return Err(BackendError);
		}
		self.resets.push(qubit);
		Ok(())
	}

	fn barrier(&mut self, qubits: &[usize]) -> std::result::Result<(), Self::Error> {
		self.barriers.push(qubits.to_vec());
		Ok(())
	}
}

fn signed(value: i128) -> Result<ClassicalValue> {
	Ok(ClassicalValue::Scalar(ScalarValue::signed(
		Width::new(64)?,
		value,
	)?))
}

#[gtest]
fn shared_builder_expressions_preserve_materialized_evaluation_and_occurrences() -> Result<()> {
	let mut builder = quest_language::semantic::builder::Builder::new()?;
	let q = builder.qubit("q", 1)?;
	let mut angle = builder.floating::<64>(0.125)?;
	for _ in 0..3 {
		angle = angle.add(&angle)?;
	}
	for _ in 0..2 {
		builder.gate(
			GateKind::Rx,
			std::slice::from_ref(&angle),
			std::slice::from_ref(&q),
		)?;
	}
	let program = builder.finish(CompileLimits::default())?.into_ssa()?;
	let mut backend = RecordingBackend::default();
	Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	expect_eq!(backend.gates.len(), 2);
	for gate in &backend.gates {
		expect_eq!(gate.gate, GateKind::Rx);
		expect_eq!(&gate.parameters, &vec![1.0f64.to_bits()]);
		expect_eq!(&gate.targets, &vec![0]);
	}
	Ok(())
}

fn output_i128(output: &quest_language::vm::RunOutput, name: &str) -> Result<i128> {
	Ok(output
		.outputs
		.get(name)
		.ok_or_else(|| std::io::Error::other("missing output"))?
		.as_scalar()
		.ok_or_else(|| std::io::Error::other("output is not scalar"))?
		.to_i128()?)
}

#[gtest]
fn duplicate_input_insertion_preserves_the_original_value() -> Result<()> {
	let mut inputs = RunInputs::default();
	inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(true)))?;
	verify_true!(
		inputs
			.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(false)))
			.is_err()
	)?;
	expect_true!(
		inputs
			.get("flag")
			.and_then(ClassicalValue::as_scalar)
			.ok_or_else(|| std::io::Error::other("missing retained input"))?
			.to_bool()?
	);
	Ok(())
}

fn item<T>(values: &[T], index: usize) -> Result<&T> {
	values
		.get(index)
		.ok_or_else(|| std::io::Error::other("missing test fixture item").into())
}

fn failed<T, E>(result: std::result::Result<T, E>) -> Result<E> {
	result
		.err()
		.ok_or_else(|| std::io::Error::other("expected runtime failure").into())
}

#[gtest]
fn both_interpreter_paths_reject_an_invalid_array_shape_before_the_first_request() -> Result<()> {
	let program = compile("qubit q; x q; input array[int, 2] xs; output int n = xs[0];")?;
	let prepared = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
	let mut inputs = RunInputs::default();
	inputs.insert("xs", ClassicalValue::Array(vec![signed(7)?]))?;
	let interpreter = Interpreter::default();
	let mut backend = RecordingBackend::default();
	for error in [
		failed(interpreter.run(&program, &mut backend, &inputs, &[]))?,
		failed(interpreter.run_prepared(&program, &prepared, &mut backend, &inputs, &[]))?,
	] {
		expect_true!(matches!(&error.cause, RuntimeCause::InputType(name) if name == "xs"));
		expect_true!(error.span.is_some());
	}
	expect_true!(backend.gates.is_empty());
	Ok(())
}

#[gtest]
fn verified_gate_body_barriers_fail_during_buffering_at_the_edited_instruction() -> Result<()> {
	use quest_language::ssa::InstructionKind;
	for all in [false, true] {
		let mut candidate = compile("gate fenced a { h a; } qubit q; fenced q;")?.into_unverified();
		let gate = candidate
			.blocks
			.iter_mut()
			.flat_map(|b| &mut b.instructions)
			.find(|op| matches!(op.kind, InstructionKind::Gate { .. }))
			.or_fail()?;
		gate.kind = InstructionKind::Barrier { all };
		let span = gate.span.or_fail()?;
		let program = candidate.verify(CompileLimits::default())?;
		let dispatch = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
		let vm = Interpreter::default();
		let inputs = RunInputs::default();
		for prepared in [false, true] {
			let mut backend = RecordingBackend::default();
			let error = if prepared {
				failed(vm.run_prepared(&program, &dispatch, &mut backend, &inputs, &[]))?
			} else {
				failed(vm.run(&program, &mut backend, &inputs, &[]))?
			};
			verify_true!(matches!(
				error.cause,
				RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
			))?;
			verify_eq!(*error.span.or_fail()?, span)?;
			verify_eq!(error.context.len(), 2)?;
			verify_true!(backend.barriers.is_empty())?;
		}
	}
	Ok(())
}

#[gtest]
fn end_in_a_void_subroutine_resumes_the_caller() -> Result<()> {
	for source in [
		"def finish() { end; } finish(); qubit q; x q;",
		"def stop(qubit q) { end; } qubit q; stop(q); x q;",
	] {
		let program = compile(source)?;
		let dispatch = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
		let vm = Interpreter::default();
		let inputs = RunInputs::default();
		let mut direct = RecordingBackend::default();
		let mut prepared = RecordingBackend::default();
		vm.run(&program, &mut direct, &inputs, &[])?;
		vm.run_prepared(&program, &dispatch, &mut prepared, &inputs, &[])?;
		for backend in [direct, prepared] {
			verify_eq!(backend.gates.len(), 1)?;
			let gate = backend.gates.first().or_fail()?;
			expect_eq!(gate.gate, GateKind::X);
			expect_eq!(gate.targets, [0]);
		}
	}
	Ok(())
}

#[gtest]
fn executes_cfg_backedges_branches_returns_and_owned_outputs() -> Result<()> {
	let program = compile(
		"def add(int n) -> int { return n + 1; } input bool flag; int n = 0; while (n < 3) { n += 1; } if (flag) { n = add(n); } output int answer = n;",
	)?;
	for (flag, expected) in [(false, 3), (true, 4)] {
		let mut inputs = RunInputs::default();
		inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(flag)))?;
		let mut backend = RecordingBackend::default();
		let output = Interpreter::default().run(&program, &mut backend, &inputs, &[])?;
		expect_eq!(output_i128(&output, "answer")?, expected);
		expect_true!(backend.gates.is_empty());
	}
	Ok(())
}

#[gtest]
fn executes_break_continue_nested_calls_and_scalar_builtins() -> Result<()> {
	let program = compile(
		"def inner(int n) -> int { return n + 1; } def outer(int n) -> int { return inner(n); } int sum=0; for int i in [0:1:6] { if (i == 2) { continue; } if (i == 5) { break; } sum += i; } output int answer=outer(sum)+popcount(uint(15));",
	)?;
	let mut backend = RecordingBackend::default();
	let output = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	expect_eq!(output_i128(&output, "answer")?, 13);
	expect_true!(backend.gates.is_empty());
	Ok(())
}

#[gtest]
fn arrays_mutable_references_and_runtime_alias_checks_use_actual_indices() -> Result<()> {
	let program = compile(
		"def bump(mutable array[int,2] xs) { xs[1] += 4; } array[int,2] values = {1,2}; bump(values); output array[int,2] answer = values;",
	)?;
	let mut backend = RecordingBackend::default();
	let output = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	let values = output.outputs["answer"]
		.as_array()
		.ok_or_else(|| std::io::Error::other("output is not array"))?;
	expect_eq!(
		item(values, 0)?
			.as_scalar()
			.ok_or_else(|| std::io::Error::other("array item is not scalar"))?
			.to_i128()?,
		1
	);
	expect_eq!(
		item(values, 1)?
			.as_scalar()
			.ok_or_else(|| std::io::Error::other("array item is not scalar"))?
			.to_i128()?,
		6
	);

	let alias = compile(
		"def touch(mutable array[int,2] a, mutable array[int,2] b) { a[0] = 1; b[0] = 2; } input int i; input int j; array[int,2,2] values = {{0,0},{0,0}}; touch(values[i], values[j]);",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert("i", signed(1)?)?;
	inputs.insert("j", signed(1)?)?;
	let error = failed(Interpreter::default().run(&alias, &mut backend, &inputs, &[]))?;
	verify_true!(matches!(error.cause, RuntimeCause::Alias))?;
	Ok(())
}

#[gtest]
fn captures_dynamic_parameters_and_user_gate_adjoint_powers_are_exactly_ordered() -> Result<()> {
	use quest_language::syntax::{ExpressionKind, StatementKind};
	let source = SourceSnapshot::new(
		SourceId::new(41),
		"vm",
		"gate pair(a) q { rx(a) q; x q; } qubit[2] q; float theta = 0.25; negctrl @ inv @ pow(2) @ pair(theta) q[0], q[1];",
	);
	let mut module = parse_source(&source)?;
	let theta = module
		.statements
		.iter_mut()
		.find_map(|statement| match &mut statement.kind {
			StatementKind::Declare {
				name, initializer, ..
			} if name == "theta" => initializer.as_mut(),
			_ => None,
		})
		.or_fail()?;
	theta.kind = ExpressionKind::Capture(0);
	let program = admit(module, CompileLimits::default())?.into_ssa()?;
	let capture = ScalarValue::floating(quest_language::classical::FloatWidth::F64, 0.375)?;
	let mut backend = RecordingBackend::default();
	let output =
		Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[capture])?;
	expect_eq!(output.completed_measurements, 0);
	expect_eq!(output.completed_resets, 0);
	expect_eq!(backend.gates.len(), 4);
	expect_eq!(item(&backend.gates, 0)?.gate, GateKind::X);
	expect_true!(item(&backend.gates, 0)?.inverse);
	expect_eq!(item(&backend.gates, 1)?.gate, GateKind::Rx);
	expect_true!(item(&backend.gates, 1)?.inverse);
	expect_eq!(item(&backend.gates, 2)?, item(&backend.gates, 0)?);
	expect_eq!(item(&backend.gates, 3)?, item(&backend.gates, 1)?);
	for gate in &backend.gates {
		expect_eq!(gate.controls, vec![(0, false)]);
	}
	expect_eq!(
		item(&backend.gates, 1)?.parameters,
		vec![0.375f64.to_bits()]
	);
	Ok(())
}

#[gtest]
fn intrinsic_and_explicit_controls_measurement_reset_and_barrier_are_dispatched() -> Result<()> {
	let program = compile(
		"qubit[3] q; ctrl @ cx q[0], q[1], q[2]; bit result = measure q[2]; if (bool(result)) { reset q[1]; } barrier q[2], q[0]; output bit answer = result;",
	)?;
	let mut backend = RecordingBackend {
		measurements: vec![true],
		..RecordingBackend::default()
	};
	let output = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	expect_eq!(backend.gates.len(), 1);
	expect_eq!(item(&backend.gates, 0)?.gate, GateKind::Cx);
	expect_eq!(item(&backend.gates, 0)?.targets, vec![2]);
	expect_eq!(
		item(&backend.gates, 0)?.controls,
		vec![(0, true), (1, true)]
	);
	expect_eq!(backend.resets, vec![1]);
	expect_eq!(backend.barriers, vec![vec![2, 0]]);
	expect_eq!(output.completed_measurements, 1);
	expect_eq!(output.completed_resets, 1);
	expect_eq!(
		output
			.outputs
			.get("answer")
			.and_then(ClassicalValue::as_scalar)
			.ok_or_else(|| std::io::Error::other("missing answer"))?
			.raw_bits()?,
		1
	);
	Ok(())
}

fn captured_rotations() -> Result<quest_language::ssa::VerifiedProgram> {
	let mut builder = quest_language::semantic::builder::Builder::new()?;
	let targets = [builder.qubit("q", 2)?];
	let angle = [builder.capture(0)?];
	builder.gate(GateKind::Rx, &angle, &targets)?;
	builder.gate(GateKind::Rz, &angle, &targets)?;
	Ok(builder.finish(CompileLimits::default())?.into_ssa()?)
}

#[gtest]
fn dispatch_ids_isolate_publications_and_survive_clone_and_replay() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let program = captured_rotations()?;
	let reverified = program.program().clone().verify(CompileLimits::default())?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(-3.0f64..3.0), |angle| {
		let mut published = std::collections::BTreeSet::new();
		for (ssa, value) in [
			(&program, angle),
			(&program, -angle),
			(&program, angle),
			(&reverified, angle),
		] {
			let captures = [ScalarValue::floating(FloatWidth::F64, value)?];
			let dispatch = prepare_dispatch(ssa, &captures, InterpreterLimits::default())?;
			let ids = dispatch.gates().map(|(id, _)| id).collect::<Vec<_>>();
			prop_assert_eq!(ids.len(), 4);
			prop_assert!(ids.is_sorted());
			prop_assert!(ids.iter().all(|&id| published.insert(id)));
			let cloned = dispatch.clone();
			prop_assert!(cloned.gates().map(|(id, _)| id).eq(ids.iter().copied()));
			for replay in [&dispatch, &cloned] {
				let mut backend = RecordingBackend::default();
				Interpreter::default().run_prepared(
					ssa,
					replay,
					&mut backend,
					&RunInputs::default(),
					&captures,
				)?;
				prop_assert!(backend.prepared.iter().map(|(id, _)| id).eq(&ids));
				for gate in &backend.gates {
					prop_assert_eq!(gate.parameters.as_slice(), &[value.to_bits()]);
				}
			}
		}
		Ok(())
	})?;
	Ok(())
}

#[gtest]
fn retained_bytes_include_the_publication_even_without_static_gates() -> Result<()> {
	let program = compile("input float theta; qubit q; rx(theta) q;")?;
	let dispatch = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
	verify_eq!(dispatch.occurrences(), 0)?;
	expect_ge!(dispatch.retained_bytes(), std::mem::size_of_val(&dispatch));
	Ok(())
}

#[gtest]
fn prepared_zero_power_occurrence_retains_its_request_index() -> Result<()> {
	let program = compile("qubit q; pow(0) @ x q;")?;
	let dispatch = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
	verify_eq!(dispatch.occurrences(), 1)?;
	verify_eq!(dispatch.gates().count(), 0)?;
	// Even an empty occurrence retains its identity and a request vector.
	let entry = size_of::<((quest_language::ssa::BlockId, usize), Vec<()>)>();
	expect_ge!(
		dispatch.retained_bytes(),
		std::mem::size_of_val(&dispatch).saturating_add(entry)
	);
	Ok(())
}

#[gtest]
fn prepared_dispatch_shares_the_vm_budget_and_releases_incomplete_gates() -> Result<()> {
	let program = compile("qubit q; pow(2) @ x q; h q;")?;
	let one_lane = compile("qubit q; pow(0) @ x q; h q;")?;
	let allowance =
		prepare_dispatch(&one_lane, &[], InterpreterLimits::default())?.retained_bytes();
	let storage_bytes = quest_language::vm::runtime_storage(&program, 1)
		.and_then(|scratch| scratch.checked_add(allowance))
		.ok_or_else(|| std::io::Error::other("fixture storage overflow"))?;
	let limits = InterpreterLimits {
		storage_bytes,
		call_frames: 1,
		..InterpreterLimits::default()
	};
	let dispatch = prepare_dispatch(&program, &[], limits)?;
	expect_le!(dispatch.retained_bytes(), allowance);
	let gates = dispatch
		.gates()
		.map(|(_, gate)| gate.gate)
		.collect::<Vec<_>>();
	expect_eq!(gates, vec![GateKind::H]);
	let mut backend = RecordingBackend::default();
	Interpreter::new(limits).run_prepared(
		&program,
		&dispatch,
		&mut backend,
		&RunInputs::default(),
		&[],
	)?;
	let executed = backend
		.gates
		.iter()
		.map(|gate| gate.gate)
		.collect::<Vec<_>>();
	expect_eq!(executed, vec![GateKind::X, GateKind::X, GateKind::H]);
	Ok(())
}

#[gtest]
fn prepared_broadcasts_reuse_operands_and_match_buffered_user_gates() -> Result<()> {
	let program = compile(
		"gate turn(a) q { rx(a) q; } qubit[2] controls; qubit[2] targets; pow(2) @ negctrl @ turn(0.5) controls, targets;",
	)?;
	let mut backend = RecordingBackend::default();
	let output = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	expect_eq!(output.allocated_qubits, 4);
	expect_eq!(backend.gates.len(), 4);
	expect_eq!(item(&backend.gates, 0)?.targets, vec![2]);
	expect_eq!(item(&backend.gates, 0)?.controls, vec![(0, false)]);
	expect_eq!(item(&backend.gates, 1)?.targets, vec![3]);
	expect_eq!(item(&backend.gates, 1)?.controls, vec![(1, false)]);

	let builtin = compile(
		"qubit[2] controls; qubit[2] targets; pow(2) @ negctrl @ rx(0.5) controls, targets;",
	)?;
	let prepared = prepare_dispatch(&builtin, &[], InterpreterLimits::default())?;
	let operands = prepared
		.gates()
		.map(|(id, request)| (id, operand_addresses(request)))
		.collect::<Vec<_>>();
	verify_eq!(operands.len(), 4)?;
	let inputs = RunInputs::default();
	let mut dynamic = RecordingBackend::default();
	let expected = Interpreter::default().run(&builtin, &mut dynamic, &inputs, &[])?;
	expect_eq!(dynamic.gates, backend.gates);
	for _ in 0..2 {
		let mut replay = RecordingBackend::default();
		let actual =
			Interpreter::default().run_prepared(&builtin, &prepared, &mut replay, &inputs, &[])?;
		expect_eq!(actual, expected);
		expect_eq!(replay.gates, dynamic.gates);
		expect_eq!(replay.prepared, operands);
	}
	let mut interrupted = RecordingBackend {
		fail_after: Some(2),
		..RecordingBackend::default()
	};
	let error = failed(Interpreter::default().run_prepared(
		&builtin,
		&prepared,
		&mut interrupted,
		&inputs,
		&[],
	))?;
	verify_true!(matches!(error.cause, RuntimeCause::Backend(_)))?;
	expect_eq!(error.completed_measurements, 0);
	expect_eq!(error.completed_resets, 0);

	// Charge the whole broadcast before its first effect, even on replay.
	for steps in 0..expected.steps {
		let mut backend = RecordingBackend::default();
		let vm = Interpreter::new(InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		});
		let error = failed(vm.run_prepared(&builtin, &prepared, &mut backend, &inputs, &[]))?;
		verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
		expect_true!(backend.gates.is_empty() || backend.gates.len() == operands.len());
		expect_eq!(error.completed_measurements, 0);
		expect_eq!(error.completed_resets, 0);
	}
	Ok(())
}

#[gtest]
fn physically_allocates_verified_partially_initialized_arrays_and_bitstrings() -> Result<()> {
	let program = compile(
		"array[int,2] values; values[0]=3; values[1]=4; bit[2] bits; bits[0]=bit(true); bits[1]=bit(false); output int answer=values[0]+values[1]; output bit[2] flags=bits;",
	)?;
	let mut backend = RecordingBackend::default();
	let output = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	expect_eq!(output_i128(&output, "answer")?, 7);
	expect_eq!(
		output
			.outputs
			.get("flags")
			.and_then(ClassicalValue::as_scalar)
			.ok_or_else(|| std::io::Error::other("missing flags"))?
			.raw_bits()?,
		1
	);
	Ok(())
}

#[gtest]
fn dynamic_indices_and_all_runtime_limits_fail_before_unsafe_progress() -> Result<()> {
	let indexed = compile("input int i; array[int,2] xs = {1,2}; output int answer = xs[i];")?;
	let mut inputs = RunInputs::default();
	inputs.insert("i", signed(2)?)?;
	let mut backend = RecordingBackend::default();
	let error = failed(Interpreter::default().run(&indexed, &mut backend, &inputs, &[]))?;
	verify_true!(matches!(error.cause, RuntimeCause::Value(_)))?;

	let endless = compile("while (true) { }")?;
	let error = failed(
		Interpreter::new(InterpreterLimits {
			steps: 8,
			..InterpreterLimits::default()
		})
		.run(&endless, &mut backend, &RunInputs::default(), &[]),
	)?;
	verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;

	let calls = compile("def c() { } def b() { c(); } def a() { b(); } a();")?;
	let error = failed(
		Interpreter::new(InterpreterLimits {
			call_frames: 2,
			..InterpreterLimits::default()
		})
		.run(&calls, &mut backend, &RunInputs::default(), &[]),
	)?;
	verify_true!(matches!(error.cause, RuntimeCause::FrameLimit))?;

	let error = failed(
		Interpreter::new(InterpreterLimits {
			storage_bytes: 1,
			..InterpreterLimits::default()
		})
		.run(&indexed, &mut backend, &inputs, &[]),
	)?;
	verify_true!(matches!(error.cause, RuntimeCause::StorageLimit))?;

	let powered = compile("gate pair q { x q; h q; } qubit q; pow(100) @ pair q;")?;
	let error = failed(
		Interpreter::new(InterpreterLimits {
			steps: 20,
			..InterpreterLimits::default()
		})
		.run(&powered, &mut backend, &RunInputs::default(), &[]),
	)?;
	verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
	expect_true!(backend.gates.is_empty());
	Ok(())
}

#[gtest]
fn first_classical_failure_identifies_the_innermost_call() -> Result<()> {
	let text = "def quotient(int d) -> int { return 7 / d; }
		def outer(int n) -> int { return quotient(n); }
		input int divisor; output int answer = outer(divisor);
		qubit q; x q[1 + divisor];";
	let program = compile(text)?;
	let mut inputs = RunInputs::default();
	inputs.insert("divisor", signed(0)?)?;
	let mut backend = RecordingBackend::default();
	let error = failed(Interpreter::default().run(&program, &mut backend, &inputs, &[]))?;
	expect_true!(matches!(
		error.cause,
		RuntimeCause::Value(quest_language::classical::ValueError::DivisionByZero)
	));
	expect_eq!(error.context.len(), 3);
	expect_eq!(error.block, error.context.last().map(|frame| frame.block));
	expect_true!(error.instruction.is_some());
	expect_eq!(
		error.span.or_fail()?.range().start,
		text.find("7 / d").or_fail()?
	);
	Ok(())
}

#[gtest]
fn step_exhaustion_identifies_the_callee_block_or_instruction() -> Result<()> {
	let text = "def clear(qubit q) { reset q; } qubit q; clear(q);";
	let program = compile(text)?;
	// Entry, block, allocation, call and callee entry cost five steps.
	// The callee's block, reset instruction, qubit and return each cost one more.
	for steps in 5..=8 {
		let vm = Interpreter::new(InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		});
		let mut backend = RecordingBackend::default();
		let error = failed(vm.run(&program, &mut backend, &RunInputs::default(), &[]))?;
		expect_true!(matches!(error.cause, RuntimeCause::StepLimit));
		expect_eq!(error.context.len(), 2);
		expect_eq!(error.block, error.context.last().map(|frame| frame.block));
		expect_eq!(error.completed_measurements, 0);
		expect_eq!(error.completed_resets, usize::from(steps == 8));
		if steps == 5 || steps == 8 {
			expect_eq!(error.instruction, None);
		} else {
			expect_eq!(error.instruction, Some(0));
			expect_eq!(
				error.span.or_fail()?.range().start,
				text.find("reset").or_fail()?
			);
		}
	}
	Ok(())
}

#[gtest]
fn failed_measurements_and_resets_exclude_the_failing_qubit() -> Result<()> {
	let text = "def sample(qubit[3] q) { h q; bit[3] result = measure q; barrier q; reset q; }
		qubit[3] data; for int i in [0:1] { sample(data); }";
	let program = compile(text)?;
	let mut sources = quest_language::SourceMap::default();
	sources.insert(SourceSnapshot::new(SourceId::new(41), "vm", text))?;
	for (fail_measurement, fail_reset, measurements, resets, note) in [
		(Some(0), None, 0, 0, "0 measurements and 0 resets"),
		(Some(1), None, 1, 0, "1 measurement and 0 resets"),
		(None, Some(1), 3, 1, "3 measurements and 1 reset"),
	] {
		let mut backend = RecordingBackend {
			fail_measurement,
			fail_reset,
			..RecordingBackend::default()
		};
		let error =
			failed(Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[]))?;
		expect_true!(matches!(error.cause, RuntimeCause::Backend(_)));
		expect_eq!(error.context.len(), 2);
		expect_eq!(error.completed_measurements, measurements);
		expect_eq!(error.completed_resets, resets);
		expect_eq!(
			error.diagnostic(&sources).notes,
			vec![format!("{note} completed before failure")]
		);
	}
	let mut backend = RecordingBackend::default();
	let output = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	expect_eq!(output.completed_measurements, 6);
	expect_eq!(output.completed_resets, 6);
	Ok(())
}

#[gtest]
fn backend_failures_retain_location_context_and_measurement_and_reset_counts() -> Result<()> {
	let text = "qubit[2] q; x q[0]; h q[1];";
	let source = SourceSnapshot::new(SourceId::new(41), "vm", text);
	let program = compile(text)?;
	let mut backend = RecordingBackend {
		fail_after: Some(1),
		..RecordingBackend::default()
	};
	let error =
		failed(Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[]))?;
	verify_true!(matches!(error.cause, RuntimeCause::Backend(_)))?;
	expect_eq!(error.completed_measurements, 0);
	expect_eq!(error.completed_resets, 0);
	expect_true!(error.block.is_some());
	expect_true!(error.instruction.is_some());
	expect_true!(error.span.is_some());
	expect_false!(error.context.is_empty());
	let mut sources = quest_language::SourceMap::default();
	sources.insert(source)?;
	let diagnostic = error.diagnostic(&sources);
	drop(program);
	drop(sources);
	diagnostic.validate_sources()?;
	expect_eq!(diagnostic.stage, quest_language::Stage::Execution);
	expect_true!(matches!(
		diagnostic.provenance.entity,
		Some(quest_language::diagnostic::Entity::Operation(_))
	));
	expect_false!(diagnostic.provenance.execution.is_empty());
	expect_eq!(diagnostic.labels.len(), 1);
	expect_true!(diagnostic.notes[0].contains("0 measurements and 0 resets"));
	Ok(())
}

#[gtest]
fn range_advance_handles_signed_and_unsigned_boundaries_and_zero_step_assertion() -> Result<()> {
	let text = "input int start; input int step; input int end; int count = 0; for int i in [start:step:end] { count += 1; } output int answer = count;";
	let ranges = compile(text)?;
	let mut backend = RecordingBackend::default();
	let mut inputs = RunInputs::default();
	inputs.insert(
		"start",
		signed(
			i128::from(i64::MAX)
				.checked_sub(1)
				.ok_or_else(|| std::io::Error::other("fixture subtraction overflow"))?,
		)?,
	)?;
	inputs.insert("step", signed(2)?)?;
	inputs.insert("end", signed(i128::from(i64::MAX))?)?;
	let output = Interpreter::default().run(&ranges, &mut backend, &inputs, &[])?;
	expect_eq!(output_i128(&output, "answer")?, 1);

	let unsigned = compile(
		"input uint start; input uint step; input uint end; int count = 0; for uint i in [start:step:end] { count += 1; } output int answer = count;",
	)?;
	let width = Width::new(64)?;
	let mut unsigned_inputs = RunInputs::default();
	unsigned_inputs.insert(
		"start",
		ClassicalValue::Scalar(ScalarValue::unsigned(width, u64::MAX - 1)?),
	)?;
	unsigned_inputs.insert(
		"step",
		ClassicalValue::Scalar(ScalarValue::unsigned(width, 2)?),
	)?;
	unsigned_inputs.insert(
		"end",
		ClassicalValue::Scalar(ScalarValue::unsigned(width, u64::MAX)?),
	)?;
	let output = Interpreter::default().run(&unsigned, &mut backend, &unsigned_inputs, &[])?;
	expect_eq!(output_i128(&output, "answer")?, 1);

	let mut zero_inputs = RunInputs::default();
	zero_inputs.insert("start", signed(0)?)?;
	zero_inputs.insert("step", signed(0)?)?;
	zero_inputs.insert("end", signed(1)?)?;
	let error = failed(Interpreter::default().run(&ranges, &mut backend, &zero_inputs, &[]))?;
	verify_true!(matches!(error.cause, RuntimeCause::Assertion(_)))?;
	expect_eq!(
		error.span.or_fail()?.range().start,
		text.find("step:end").or_fail()?
	);
	expect_eq!(error.completed_measurements, 0);
	expect_eq!(error.completed_resets, 0);
	Ok(())
}

#[gtest]
fn integer_gate_powers_preserve_signed_adjoint_and_runtime_unsigned_counts() -> Result<()> {
	let program = compile(
		"gate pair q { h q; s q; } input uint[8] count; qubit q; pow(-1) @ pair q; pow(count) @ x q; pow(int(true)) @ z q; pow(uint[1](bit(true))) @ h q;",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"count",
		ClassicalValue::Scalar(ScalarValue::unsigned(Width::new(8)?, 3)?),
	)?;
	let mut backend = RecordingBackend::default();
	Interpreter::default().run(&program, &mut backend, &inputs, &[])?;
	verify_eq!(backend.gates.len(), 7)?;
	verify_eq!(item(&backend.gates, 0)?.gate, GateKind::S)?;
	verify_eq!(item(&backend.gates, 1)?.gate, GateKind::H)?;
	verify_that!(
		backend.gates.iter().take(2).all(|gate| gate.inverse),
		eq(true)
	)?;
	verify_that!(
		backend
			.gates
			.iter()
			.skip(2)
			.take(3)
			.all(|gate| gate.gate == GateKind::X && !gate.inverse),
		eq(true)
	)?;
	verify_eq!(item(&backend.gates, 5)?.gate, GateKind::Z)?;
	verify_eq!(item(&backend.gates, 6)?.gate, GateKind::H)?;
	Ok(())
}

#[gtest]
fn user_gate_angle_arguments_use_radians_without_permitting_float_casts() -> Result<()> {
	let program = compile(
		"gate turn(theta) q { rx(theta) q; } input angle[8] theta; qubit q; turn(theta) q;",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"theta",
		ClassicalValue::Scalar(ScalarValue::angle_bits(Width::new(8)?, 128)?),
	)?;
	let mut backend = RecordingBackend::default();
	Interpreter::default().run(&program, &mut backend, &inputs, &[])?;
	verify_eq!(backend.gates.len(), 1)?;
	verify_eq!(
		item(&backend.gates, 0)?.parameters.as_slice(),
		&[std::f64::consts::PI.to_bits()]
	)?;
	Ok(())
}

#[gtest]
fn static_gate_choices_keep_signed_counts_and_the_original_source_steps() -> Result<()> {
	let program = compile(
		"gate choose q {
            if (sqrt(4.0) == 2.0) { pow(-int(sqrt(4.0))) @ s q; }
            else { rz(1.0 / 0.0) q; }
        } qubit q; choose q;",
	)?;
	let mut backend = RecordingBackend::default();
	let result = Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	verify_eq!(backend.gates.len(), 2)?;
	verify_true!(
		backend
			.gates
			.iter()
			.all(|gate| gate.gate == GateKind::S && gate.inverse)
	)?;
	// Main uses five steps. The gate uses one frame, three blocks and their
	// terminators, nine instructions, two dispatches and two replays.
	verify_eq!(result.steps, 25)
}

#[gtest]
fn static_gate_expressions_can_select_a_literal_bit_or_array_element() -> Result<()> {
	let program = compile(
		r#"gate pick q { if (bool("01"[0])) { pow({{1, 2}, {3, 4}}[0, -1]) @ x q; } } qubit q; pick q;"#,
	)?;
	let mut backend = RecordingBackend::default();
	Interpreter::default().run(&program, &mut backend, &RunInputs::default(), &[])?;
	verify_eq!(backend.gates.len(), 2)?;
	verify_true!(backend.gates.iter().all(|gate| gate.gate == GateKind::X))
}
