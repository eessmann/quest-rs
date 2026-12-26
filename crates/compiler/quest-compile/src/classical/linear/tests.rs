use super::optimize;
use crate::classical::{
	OptimizationLimits,
	fixtures::{Recorder, compile, integer},
};
use googletest::prelude::*;
use quest_language::{
	semantic::CompileLimits,
	ssa::linear::InstructionKind as K,
	vm::{RunInputs, linear::Interpreter},
};
#[gtest]
fn folded_branches_keep_registers_through_joins_and_reanchor_the_exact_claim() -> Result<()> {
	let program = compile(
		"qubit[2] q; qubit r; int n=1+2; if(n==3){x q[1];}else{reset r;} cx q[0],r; output int result=n;",
	)?;
	let before = program.snapshot();
	let (optimized, report) = optimize(program, OptimizationLimits::default())?;
	verify_that!(report.constants_folded, gt(0))?;
	verify_eq!(report.branches_simplified, 1)?;
	verify_that!(report.unreachable_blocks_removed, gt(0))?;
	verify_eq!(
		report.claim().input(),
		crate::OptimizerSnapshot::Structured(before)
	)?;
	verify_eq!(
		report.claim().output(),
		crate::OptimizerSnapshot::Structured(optimized.snapshot())
	)?;
	verify_eq!(report.claim().kind(), crate::PassClaim::ExactAlgebra)?;
	verify_eq!(optimized.reachable_reset(), false)?;
	verify_eq!(
		optimized
			.blocks()
			.iter()
			.flat_map(|b| &b.instructions)
			.filter(|i| matches!(i.kind, K::Gate { .. }))
			.count(),
		2
	)?;
	Ok(())
}

#[gtest]
fn common_expressions_reach_checked_operands_powers_and_mutable_references() -> Result<()> {
	let program = compile(
		"
	def update(mutable array[int,2] row,qubit target) {row[0]+=1; x target;}
	input int i; int j=i; qubit[2] q; array[int,2,2] a={{1,2},{3,4}};
	pow(j+1) @ x q[j+1]; update(a[j+1],q[j+1]); output int result=a[j+1][0];",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert("i", integer(0)?)?;
	let (optimized, report) = optimize(program, OptimizationLimits::default())?;
	let mut backend = Recorder::default();
	let result = Interpreter::default().run(&optimized, &mut backend, &inputs, &[])?;
	verify_eq!(result.outputs.get("result"), Some(&integer(4)?))?;
	verify_eq!(backend.0, vec![1, 1])?;
	verify_that!(report.common_expressions_removed, gt(0))?;
	Ok(())
}

#[gtest]
fn removing_the_last_ordered_work_in_a_callee_preserves_the_first_failure() -> Result<()> {
	let program = compile(
		"
	def leaf(qubit t) { int n=1+2; if(n==3){x t;}else{reset t;} }
	def outer(qubit t) {leaf(t);}
	qubit q; input int d; outer(q); bit b=measure q; int unused=1/d; reset q; int later=2/d;",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert("d", integer(0)?)?;
	let vm = Interpreter::default();
	let before = vm
		.run(&program, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	let (optimized, report) = optimize(program, OptimizationLimits::default())?;
	verify_that!(report.dead_instructions_removed, gt(0))?;
	let after = vm
		.run(&optimized, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	verify_eq!(after.cause.to_string(), before.cause.to_string())?;
	verify_eq!(after.span, before.span)?;
	verify_eq!(after.completed_measurements, 1)?;
	verify_eq!(after.completed_resets, 0)?;
	Ok(())
}

#[gtest]
fn folding_a_storage_index_does_not_turn_deferred_bounds_failure_into_rejection() -> Result<()> {
	let program = compile(
		"qubit q; array[int,2] a={0,1}; int j=int(sqrt(9.0)); bit b=measure q; output int value=a[j]; reset q;",
	)?;
	let inputs = RunInputs::default();
	let vm = Interpreter::default();
	let before = vm
		.run(&program, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	let (optimized, _) = optimize(program, OptimizationLimits::default())?;
	let after = vm
		.run(&optimized, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	verify_eq!(after.cause.to_string(), before.cause.to_string())?;
	verify_eq!(after.span, before.span)?;
	verify_eq!(after.completed_measurements, 1)?;
	verify_eq!(after.completed_resets, 0)?;
	Ok(())
}

#[gtest]
fn duplicate_dynamic_indices_are_still_checked_for_mutable_aliases_at_execution() -> Result<()> {
	let program = compile(
		"
	def touch(mutable array[int,2] a,mutable array[int,2] b){a[0]=1;b[0]=2;}
	qubit q; input int i; int j=i; array[int,2,2] rows={{0,0},{0,0}};
	bit b=measure q; touch(rows[j+1],rows[j+1]); reset q;",
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert("i", integer(0)?)?;
	let vm = Interpreter::default();
	let before = vm
		.run(&program, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	verify_true!(matches!(
		before.cause,
		quest_language::vm::RuntimeCause::Alias
	))?;
	let (optimized, _) = optimize(program, OptimizationLimits::default())?;
	let after = vm
		.run(&optimized, &mut Recorder::default(), &inputs, &[])
		.err()
		.or_fail()?;
	verify_true!(matches!(
		after.cause,
		quest_language::vm::RuntimeCause::Alias
	))?;
	verify_eq!(after.span, before.span)?;
	verify_eq!(after.completed_measurements, 1)?;
	verify_eq!(after.completed_resets, 0)?;
	Ok(())
}

#[gtest]
fn a_no_op_keeps_its_snapshot_and_still_enforces_exact_limits() -> Result<()> {
	use quest_language::diagnostic::ResourceKind;
	let program = compile("qubit[2] q; x q;")?;
	let (unchanged, report) = optimize(program.clone(), OptimizationLimits::default())?;
	verify_eq!(unchanged.snapshot(), program.snapshot())?;
	verify_eq!(report.claim().kind(), crate::PassClaim::Unchanged)?;
	let exact = OptimizationLimits {
		work: report.work,
		rounds: report.analysis_rounds,
		compile: CompileLimits {
			blocks: 1,
			..CompileLimits::default()
		},
		..OptimizationLimits::default()
	};
	verify_eq!(
		optimize(program.clone(), exact)?.0.snapshot(),
		program.snapshot()
	)?;
	for (limits, kind) in [
		(
			OptimizationLimits {
				work: exact.work.saturating_sub(1),
				..exact
			},
			ResourceKind::OptimizationWork,
		),
		(
			OptimizationLimits {
				rounds: exact.rounds.saturating_sub(1),
				..exact
			},
			ResourceKind::OptimizationRounds,
		),
		(
			OptimizationLimits {
				compile: CompileLimits {
					blocks: 0,
					..exact.compile
				},
				..exact
			},
			ResourceKind::CompileBlocks,
		),
		(
			OptimizationLimits {
				storage_bytes: 1,
				..exact
			},
			ResourceKind::StorageBytes,
		),
	] {
		let error = optimize(program.clone(), limits).err().or_fail()?;
		verify_eq!(error.resource.or_fail()?.resource, kind)?;
	}
	Ok(())
}

#[gtest]
fn loops_preserve_dynamic_selections_and_signed_zero_at_a_join() -> Result<()> {
	use quest_language::{classical::ScalarValue, vm::ClassicalValue};
	let program = compile(
		"input bool flag; qubit[2] q; int i=0; float z=0.0; while(i<2){if(flag){z=0.0;}else{z=-0.0;} x q[i]; i+=1;} output float value=z;",
	)?;
	let (optimized, _) = optimize(program, OptimizationLimits::default())?;
	for (flag, expected) in [(true, 0.0f64), (false, -0.0f64)] {
		let mut inputs = RunInputs::default();
		inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(flag)))?;
		let mut backend = Recorder::default();
		let run = Interpreter::default().run(&optimized, &mut backend, &inputs, &[])?;
		verify_eq!(backend.0, vec![0, 1])?;
		let value = run
			.outputs
			.get("value")
			.and_then(ClassicalValue::as_scalar)
			.or_fail()?;
		verify_eq!(value.to_f64()?.to_bits(), expected.to_bits())?;
	}
	Ok(())
}

#[gtest]
fn disjoint_mutable_slices_still_allow_their_indices_to_fold() -> Result<()> {
	let program = compile(
		"
	def copy(mutable array[int,2] dst,readonly array[int,2] src){dst[0]=src[0];}
	array[int,2,2] rows={{1,2},{3,4}};
	copy(rows[0+0],rows[0+1]); output int value=rows[0][0];",
	)?;
	let (optimized, report) = optimize(program, OptimizationLimits::default())?;
	let result = Interpreter::default().run(
		&optimized,
		&mut Recorder::default(),
		&RunInputs::default(),
		&[],
	)?;
	verify_eq!(result.outputs.get("value"), Some(&integer(3)?))?;
	verify_that!(report.constants_folded, ge(2))?;
	Ok(())
}
