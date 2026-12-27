use googletest::prelude::*;
use quest_compile::classical::{OptimizationLimits, optimize};
use quest_language::{
	SourceId, SourceSnapshot,
	semantic::{CompileLimits, admit},
	ssa::{InstructionKind as K, VerifiedProgram},
	syntax::parse_source,
};
fn compile(source: &str) -> Result<VerifiedProgram> {
	Ok(admit(
		parse_source(&SourceSnapshot::new(SourceId::new(91), "optimizer", source))?,
		CompileLimits::default(),
	)?
	.into_ssa()?)
}
#[gtest]
fn folds_constants_and_executable_branches_without_removing_gate_occurrences() -> Result<()> {
	let original = compile("qubit q;int n=1+2;if(n==3){x q;x q;}else{z q;}output int result=n;")?;
	let snapshot = original.snapshot();
	let (optimized, report) = optimize(original, OptimizationLimits::default())?;
	verify_eq!(
		report.claim().input(),
		quest_compile::OptimizerSnapshot::Structured(snapshot)
	)?;
	verify_eq!(
		report.claim().output(),
		quest_compile::OptimizerSnapshot::Structured(optimized.snapshot())
	)?;
	verify_eq!(
		report.claim().kind(),
		quest_compile::PassClaim::ExactAlgebra
	)?;
	verify_that!(report.constants_folded, gt(0))?;
	verify_that!(report.branches_simplified, gt(0))?;
	verify_eq!(
		optimized
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.filter(|item| matches!(item.kind, K::Gate { .. }))
			.count(),
		2
	)?;
	Ok(())
}
#[gtest]
fn unchanged_classical_program_keeps_its_verified_snapshot() -> Result<()> {
	let original = compile("qubit q; x q;")?;
	let snapshot = original.snapshot();
	let (result, report) = optimize(original, OptimizationLimits::default())?;
	verify_eq!(result.snapshot(), snapshot)?;
	verify_eq!(report.claim().kind(), quest_compile::PassClaim::Unchanged)?;
	Ok(())
}

#[gtest]
fn cse_keeps_first_potential_trap_and_does_not_remove_unused_division() -> Result<()> {
	let original =
		compile("input int n;int x=n;int a=10/x;int b=10/x;int unused=1/x;output int result=a+b;")?;
	let (optimized, report) = optimize(original, OptimizationLimits::default())?;
	verify_that!(report.common_expressions_removed, gt(0))?;
	verify_eq!(
		optimized
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.filter(|item| matches!(
				item.kind,
				K::Binary {
					operator: quest_language::syntax::BinaryOperator::Divide,
					..
				}
			))
			.count(),
		2
	)?;
	Ok(())
}
#[gtest]
fn loops_with_different_incoming_values_remain_dynamic() -> Result<()> {
	let original = compile("int n=0;while(n<3){n+=1;}output int result=n;")?;
	let (optimized, _) = optimize(original, OptimizationLimits::default())?;
	verify_that!(optimized.blocks().len(), gt(1))?;
	Ok(())
}
#[gtest]
fn optimization_work_and_storage_limits_fail_transactionally() -> Result<()> {
	let program = compile("output int n=1+2;")?;
	let limits = OptimizationLimits {
		work: 0,
		..OptimizationLimits::default()
	};
	verify_that!(optimize(program.clone(), limits), err(anything()))?;
	let limits = OptimizationLimits {
		storage_bytes: 1,
		..OptimizationLimits::default()
	};
	verify_that!(optimize(program, limits), err(anything()))?;
	Ok(())
}

#[derive(Default)]
struct Backend {
	events: Vec<String>,
}
impl quest_language::vm::QuantumBackend for Backend {
	type Error = std::convert::Infallible;
	fn apply_gate(
		&mut self,
		request: quest_language::vm::GateRequest<'_>,
	) -> std::result::Result<(), Self::Error> {
		self.events
			.push(format!("{:?}:{:?}", request.gate, request.targets));
		Ok(())
	}
	fn measure(&mut self, qubit: usize) -> std::result::Result<bool, Self::Error> {
		self.events.push(format!("measure:{qubit}"));
		Ok(true)
	}
	fn reset(&mut self, qubit: usize) -> std::result::Result<(), Self::Error> {
		self.events.push(format!("reset:{qubit}"));
		Ok(())
	}
	fn barrier(&mut self, qubits: &[usize]) -> std::result::Result<(), Self::Error> {
		self.events.push(format!("barrier:{qubits:?}"));
		Ok(())
	}
}
#[gtest]
fn optimization_preserves_loops_joins_outputs_and_quantum_memory_effects() -> Result<()> {
	use quest_language::vm::{ClassicalValue, Interpreter, RunInputs};
	for source in [
		"qubit q;int n=0;while(n<3){x q;n+=1;}output int result=n;",
		"qubit q;input bool flag;int n;if(flag){n=3;}else{n=3;}if(n==3){x q;}else{z q;}output int result=n;",
		"qubit q;bit measured=measure q;reset q;barrier q;output int result=uint[1](measured);",
		"qubit q;def modify(mutable array[int,2] a){a[0]+=1;}array[int,2] a={1,2};modify(a);x q;output int result=a[0];",
	] {
		let original = compile(source)?;
		let (optimized, _) = optimize(original.clone(), OptimizationLimits::default())?;
		let mut inputs = RunInputs::default();
		if source.contains("input bool") {
			inputs.insert(
				"flag",
				ClassicalValue::Scalar(quest_language::classical::ScalarValue::boolean(false)),
			)?;
		}
		let mut left = Backend::default();
		let mut right = Backend::default();
		let before = Interpreter::default()
			.run(&original, &mut left, &inputs, &[])
			.map_err(|error| std::io::Error::other(format!("{source}: {error}")))?;
		let after = Interpreter::default().run(&optimized, &mut right, &inputs, &[])?;
		verify_eq!(before.outputs, after.outputs)?;
		verify_eq!(left.events, right.events)?;
	}
	Ok(())
}
#[gtest]
fn optimization_preserves_classical_failures_relative_to_measurements_and_resets() -> Result<()> {
	use quest_language::vm::{ClassicalValue, Interpreter, RunInputs};
	for source in [
		"qubit q;input int divisor;x q;bit b=measure q;int unused=1/divisor;reset q;z q;",
		"qubit q;x q;bit b=measure q;int unused=9223372036854775807+1;reset q;z q;",
		"qubit q;x q;bit b=measure q;float unused=sqrt(-1.0);reset q;z q;",
	] {
		let original = compile(source)?;
		let (optimized, _) = optimize(original.clone(), OptimizationLimits::default())?;
		let mut inputs = RunInputs::default();
		if source.contains("input int") {
			inputs.insert(
				"divisor",
				ClassicalValue::Scalar(quest_language::classical::ScalarValue::signed(
					quest_language::classical::Width::new(64)?,
					0,
				)?),
			)?;
		}
		let mut left = Backend::default();
		let mut right = Backend::default();
		let before = Interpreter::default()
			.run(&original, &mut left, &inputs, &[])
			.err()
			.ok_or_else(|| std::io::Error::other("original must trap"))?;
		let after = Interpreter::default()
			.run(&optimized, &mut right, &inputs, &[])
			.err()
			.ok_or_else(|| std::io::Error::other("optimized must trap"))?;
		verify_eq!(before.cause.to_string(), after.cause.to_string())?;
		verify_eq!(before.span, after.span)?;
		for failure in [before, after] {
			verify_eq!(failure.completed_measurements, 1)?;
			verify_eq!(failure.completed_resets, 0)?;
		}
	}
	Ok(())
}
#[gtest]
fn a_typed_function_that_can_end_stays_between_measurement_and_reset() -> Result<()> {
	use quest_language::vm::{Interpreter, RunInputs, RuntimeCause};

	let original = compile(
		"def stop() -> int { end; } def via() -> int { return stop(); }
		 qubit q; bit b = measure q; int x = via(); reset q; output int answer = x + (1 + 2);",
	)?;
	let (optimized, report) = optimize(original.clone(), OptimizationLimits::default())?;
	verify_that!(report.constants_folded, gt(0))?;
	for program in [original, optimized] {
		let error = Interpreter::default()
			.run(
				&program,
				&mut Backend::default(),
				&RunInputs::default(),
				&[],
			)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			error.cause,
			RuntimeCause::InvalidVerifiedProgram(
				"instruction result count changed after verification"
			)
		))?;
		verify_eq!(error.completed_measurements, 1)?;
		verify_eq!(error.completed_resets, 0)?;
		verify_eq!(error.context.len(), 2)?;

		// Bypass the call while keeping an otherwise connected order chain.
		// The independent verifier must recognize the failure in its callee.
		let mut candidate = program.into_unverified();
		let entry = candidate
			.blocks
			.iter_mut()
			.find(|b| b.region == candidate.entry)
			.or_fail()?;
		let mut steps = entry.instructions.iter_mut();
		let call = steps
			.find(|item| matches!(item.kind, K::Call { .. }))
			.or_fail()?;
		let order = call.order.take().or_fail()?;
		let reset = steps.find(|item| matches!(item.kind, K::Reset)).or_fail()?;
		let after = reset.order.as_mut().or_fail()?;
		verify_eq!(after.input, order.output)?;
		after.input = order.input;
		verify_that!(candidate.verify(CompileLimits::default()), err(anything()))?;
	}
	Ok(())
}

#[gtest]
fn signed_zero_is_not_merged_across_constants_or_phi_inputs() -> Result<()> {
	use quest_language::{
		classical::ScalarValue,
		vm::{ClassicalValue, Interpreter, RunInputs},
	};
	let program = compile(
		"input bool flag;float value;if(flag){value=0.0;}else{value=-0.0;}output float result=value;",
	)?;
	let (optimized, _) = optimize(program, OptimizationLimits::default())?;
	let mut inputs = RunInputs::default();
	inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(false)))?;
	let output = Interpreter::default().run(&optimized, &mut Backend::default(), &inputs, &[])?;
	let bits = output
		.outputs
		.get("result")
		.and_then(ClassicalValue::as_scalar)
		.ok_or_else(|| std::io::Error::other("output"))?
		.to_f64()?
		.to_bits();
	verify_eq!(bits, (-0.0f64).to_bits())?;
	Ok(())
}

#[gtest]
fn removes_dead_proven_nontrapping_computation() -> Result<()> {
	let program =
		compile("input bool flag;bool unused=flag==flag;int unused_number=1+2;qubit q;x q;")?;
	let (optimized, report) = optimize(program, OptimizationLimits::default())?;
	verify_that!(report.dead_instructions_removed, gt(0))?;
	verify_eq!(
		optimized
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.filter(|item| matches!(item.kind, K::Binary { .. }))
			.count(),
		0
	)?;
	Ok(())
}

#[gtest]
fn constant_gate_parameter_interpretation_folds_without_a_forbidden_source_cast() -> Result<()> {
	let source = "gate turn(theta) q { rx(theta) q; } qubit q; angle[8] theta = pi; turn(theta) q;";
	let original = compile(source)?;
	verify_that!(
		original
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.any(|item| matches!(item.kind, K::GateParameter { .. })),
		eq(true)
	)?;
	let (optimized, report) = optimize(original, OptimizationLimits::default())?;
	verify_that!(report.constants_folded, gt(0))?;
	verify_that!(
		optimized
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.any(|item| matches!(item.kind, K::GateParameter { .. })),
		eq(false)
	)?;
	verify_that!(optimized.blocks().iter().flat_map(|block| &block.instructions).any(|item| matches!(item.kind, K::Constant(value) if value.to_f64().ok() == Some(std::f64::consts::PI))), eq(true))?;
	Ok(())
}

#[gtest]
fn stored_runtime_indices_check_bounds_and_aliases_on_fresh_prepared_replay() -> Result<()> {
	use quest_compile::{ArtifactLimits, Constructed, Executable, Program};
	use quest_language::{
		classical::{ScalarValue, ValueError, Width},
		vm::{ClassicalValue, InterpreterLimits, RunInputs, RuntimeCause},
	};
	let source = Program::<Constructed>::parse(
		"input int i; qubit[2] q; h q[1]; cx q[i],q[1];",
		"indices.qasm",
	)?
	.verify()?
	.compile()?;
	let limits = ArtifactLimits::default();
	let encoded = source.export_compiled(limits)?;
	let loaded = Program::<Executable>::load_compiled(&encoded, limits)?;
	verify_ne!(source.ssa().snapshot(), loaded.ssa().snapshot())?;
	let original = source.dispatch().gates().next().or_fail()?.0;
	let fresh = loaded.dispatch().gates().next().or_fail()?.0;
	verify_ne!(original, fresh)?;
	for index in [0, -1, 2, -3, -2] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"i",
			ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, index)?),
		)?;
		let mut a = Backend::default();
		let mut b = Backend::default();
		let before = source.execute(&mut a, &inputs, InterpreterLimits::default());
		let after = loaded.execute(&mut b, &inputs, InterpreterLimits::default());
		if matches!(index, 0 | -2) {
			verify_eq!(before?, after?)?;
			verify_eq!(a.events, b.events)?;
			verify_eq!(b.events.len(), 2)?;
			verify_eq!(b.events.first().or_fail()?.as_str(), "H:[1]")?;
			verify_true!(b.events.last().or_fail()?.ends_with(":[1]"))?;
		} else {
			let before = before.err().or_fail()?;
			let after = after.err().or_fail()?;
			verify_eq!(before.span, after.span)?;
			verify_true!(after.span.is_some())?;
			for error in [before, after] {
				if index == -1 {
					verify_true!(matches!(error.cause, RuntimeCause::Alias))?;
				} else {
					verify_true!(
						matches!(error.cause,RuntimeCause::Value(ValueError::Index{index:bad,length:2}) if bad==index)
					)?;
				}
			}
		}
	}
	Ok(())
}
