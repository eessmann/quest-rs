use super::*;

#[gtest]
fn folded_callee_drops_a_reset_and_keeps_the_original_declarations_for_export() -> Result<()> {
	use crate::{OptimizerSnapshot::Structured, PassClaim};
	use quest_language::qasm::{ExportLimits, export_syntax};
	let invocation = compile(
		"gate unused a { h a; } def leaf(qubit t) { int n=1+2; if(n==3){x t;}else{reset t;} } def outer(qubit t){leaf(t);} qubit q; outer(q); bit b=measure q;",
	)?;
	let before = invocation.verified();
	let inputs = RunInputs::default();
	let limits = InterpreterLimits::default();
	let original = before.runnable().or_fail()?;
	let dispatch = prepare_dispatch(original, limits)?;
	verify_true!(dispatch.requires_reset())?;
	let (optimized, report) = invocation.optimize_classical(OptimizationLimits::default())?;
	let current = optimized.verified();
	verify_eq!(report.claim().kind(), PassClaim::ExactAlgebra)?;
	verify_eq!(report.claim().input(), Structured(before.snapshot()))?;
	verify_eq!(report.claim().output(), Structured(current.snapshot()))?;
	verify_eq!(report.branches_simplified, 1)?;
	verify_gt!(report.constants_folded, 0)?;
	verify_gt!(report.dead_instructions_removed, 0)?;
	verify_false!(current.reachable_reset())?;
	let entry = current.runnable().or_fail()?;
	let mut trace = Recorder::default();
	verify_true!(direct::run_prepared(entry, &dispatch, &mut trace, &inputs, limits).is_err())?;
	verify_true!(trace.0.is_empty())?;
	let replay = prepare_dispatch(entry, limits)?;
	let actual = direct::run_prepared(entry, &replay, &mut trace, &inputs, limits)?;
	verify_eq!(trace.0, [0])?;
	let expected = direct::run(original, &mut Recorder::default(), &inputs, limits)?;
	verify_eq!(actual.outputs, expected.outputs)?;
	verify_eq!(actual.completed_measurements, 1)?;
	let source = export_syntax(optimized.syntax(), ExportLimits::default())?;
	verify_true!(source.contains("unused") && source.contains("reset"))?;
	verify_eq!(
		optimized.original().verified().snapshot(),
		before.snapshot()
	)?;
	let (again, report) = optimized.optimize_classical(OptimizationLimits::default())?;
	verify_eq!(report.claim().kind(), PassClaim::Unchanged)?;
	verify_eq!(again.verified().snapshot(), current.snapshot())?;
	verify_eq!(
		direct::run_prepared(
			again.verified().runnable().or_fail()?,
			&replay,
			&mut Recorder::default(),
			&inputs,
			limits
		)?,
		actual
	)
}

#[gtest]
fn a_definition_only_change_preserves_both_select_and_conjugation_bindings() -> Result<()> {
	use crate::PassClaim;
	use quest_language::{
		Routine, Unitary,
		quantum::{Gate as Op, QuantumRegionBuilder},
		semantic::builder::{Builder, imports::GateImports},
	};
	let limits = CompileLimits::default();
	let gate = |kind| -> Result<_> {
		let mut b = QuantumRegionBuilder::new(1, 0)?;
		b.gate(kind, &[b.qubit(0)?], &[])?;
		Ok(Routine::<Unitary>::from_region(&b.finish()?, limits)?)
	};
	let zero = gate(Op::X)?.conjugated_by(&gate(Op::H)?, limits)?;
	let both = zero.select(&gate(Op::S)?, limits)?;
	let mut b = Builder::new()?;
	let _unused = b.import_gate("forgotten", gate(Op::Y)?)?;
	let child = b.import_gate("choice", both)?;
	let inputs = RunInputs::default();
	let wires = [b.qubit("q", 1)?, b.qubit("selector", 1)?];
	b.call_gate(&child, &[], &wires, &[])?;
	let caller = Invocation::structured(
		b,
		&Captures::default(),
		SourceMap::default(),
		vec![],
		limits,
	)?;
	let (optimized, report) = caller.optimize_classical(OptimizationLimits::default())?;
	verify_eq!(report.claim().kind(), PassClaim::ExactAlgebra)?;
	verify_eq!(report.unreachable_blocks_removed, 0)?;
	verify_ne!(
		caller.verified().snapshot(),
		optimized.verified().snapshot()
	)?;
	let (trace, steps) = observe(&caller, &inputs)?;
	verify_eq!(observe(&optimized, &inputs)?, (trace.clone(), steps))?;
	// This equivalent source is also executed by the independent corpus.
	let reference = compile(
		"qubit q; qubit selector; h q; negctrl @ x selector,q; inv @ h q; ctrl @ s selector,q;",
	)?;
	verify_eq!(trace, observe(&reference, &inputs)?.0)?;
	let actions = trace
		.iter()
		.map(|gate| (gate.kind, gate.inverse, gate.controls.clone()))
		.collect::<Vec<_>>();
	verify_eq!(
		actions,
		[
			(GateKind::H, false, vec![]),
			(GateKind::X, false, vec![(1, false)]),
			(GateKind::H, true, vec![]),
			(GateKind::S, false, vec![(1, true)])
		]
	)?;
	Ok(())
}

#[gtest]
fn final_binding_fails_before_adjoint_replay_after_deletion_and_pruning() -> Result<()> {
	use quest_language::ssa::{RoutineBody, gate_edits::GateEdit};
	let original = compile(
		"gate forgotten a { h a; } gate leaf(t) a { x a; x a; rz(1.0/t) a; } gate pair(t) a,b { ctrl @ leaf(t) a,b; negctrl @ leaf(t-1.0) b,a; } input float theta; qubit a; qubit b; bit m=measure a; reset a; inv @ pair(theta) a,b;",
	)?;
	let (edited, rewrites) = original.transform(|owner| -> Result<_> {
		let row = owner
			.program()
			.routines
			.iter()
			.find(|row| row.name == "leaf")
			.or_fail()?;
		let id = match &row.body {
			RoutineBody::Coherent(body) => body.bindings,
			RoutineBody::ControlFlow { .. } => None,
		}
		.or_fail()?;
		let block = owner.block_handle(id).or_fail()?;
		let mut limits = original.edit_limits(CompileLimits::default())?;
		let gates = owner.static_gates(block, &mut limits)?.or_fail()?;
		verify_eq!(
			gates
				.iter()
				.flatten()
				.take(2)
				.map(|gate| match gate.item.operation {
					quest_language::ssa::CoherentOperation::Gate { gate, .. } => Some(gate),
					_ => None,
				})
				.collect::<Vec<_>>(),
			[Some(GateKind::X), Some(GateKind::X)]
		)?;
		let edits = owner.edit_gates(
			&[GateEdit {
				block,
				positions: vec![0, 1],
				gates: vec![],
				interface: None,
			}],
			limits,
		)?;
		Ok((edits.program, edits.rewrites))
	})?;
	verify_eq!(rewrites.len(), 1)?;
	let (optimized, report) = edited.optimize_classical(OptimizationLimits::default())?;
	verify_gt!(report.unreachable_blocks_removed, 0)?;
	let bind = |value| -> Result<_> {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"theta",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, value)?),
		)?;
		Ok(inputs)
	};
	let good = bind(2.)?;
	let (before, steps) = observe(&original, &good)?;
	let rotations = before
		.iter()
		.filter(|g| g.kind == GateKind::Rz)
		.cloned()
		.collect::<Vec<_>>();
	verify_eq!(
		rotations,
		[
			Gate {
				kind: GateKind::Rz,
				parameters: vec![1.0_f64.to_bits()],
				targets: vec![0],
				controls: vec![(1, false)],
				inverse: true
			},
			Gate {
				kind: GateKind::Rz,
				parameters: vec![0.5_f64.to_bits()],
				targets: vec![1],
				controls: vec![(0, true)],
				inverse: true
			}
		]
	)?;
	for invocation in [&edited, &optimized] {
		let (after, count) = observe(invocation, &good)?;
		verify_eq!(after, rotations)?;
		// Two deleted gates, two calls, and two levels of replay.
		verify_eq!(steps, count.checked_add(8).or_fail()?)?;
	}
	let bad = bind(1.)?;
	let run = InterpreterLimits::default();
	let mut threshold = None;
	for (invocation, removed) in [(&original, 0), (&edited, 2), (&optimized, 2)] {
		let entry = invocation.verified().runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, run)?;
		let mut trace = Trace::default();
		let error = direct::run(entry, &mut trace, &bad, run).err().or_fail()?;
		verify_true!(matches!(
			error.cause,
			RuntimeCause::Value(ValueError::DivisionByZero)
		))?;
		let diagnostic = invocation.diagnostic(&error);
		verify_eq!(
			diagnostic.sources.slice(diagnostic.occurrence.or_fail()?)?,
			"1.0"
		)?;
		verify_eq!(error.completed_measurements, 1)?;
		verify_eq!(error.completed_resets, 1)?;
		verify_eq!(error.context.len(), 3)?;
		verify_true!(trace.0.is_empty())?;
		let mut reached = false;
		for budget in 1..=steps {
			let limits = InterpreterLimits {
				steps: budget,
				..run
			};
			let refusal = direct::run_prepared(entry, &dispatch, &mut trace, &bad, limits)
				.err()
				.or_fail()?;
			if matches!(refusal.cause, RuntimeCause::StepLimit) {
				continue;
			}
			verify_true!(matches!(
				refusal.cause,
				RuntimeCause::Value(ValueError::DivisionByZero)
			))?;
			verify_eq!(refusal.span, error.span)?;
			verify_eq!(refusal.context, error.context)?;
			// Only the first child has finished and paid for its replay.
			verify_eq!(
				*threshold.get_or_insert(budget),
				budget.checked_add(removed).or_fail()?
			)?;
			reached = true;
			break;
		}
		verify_true!(reached && trace.0.is_empty())?;
	}
	Ok(())
}

#[gtest]
fn the_barrier_failure_still_costs_an_original_dispatch_after_pruning() -> Result<()> {
	let original = compile("gate unused a { h a; } gate stop a { barrier a; } qubit q; stop q;")?;
	let (optimized, report) = original.optimize_classical(OptimizationLimits::default())?;
	verify_gt!(report.unreachable_blocks_removed, 0)?;
	for caller in [&original, &optimized] {
		let inputs = RunInputs::default();
		check_failure(caller, &inputs, 7, |cause| {
			matches!(cause, RuntimeCause::StepLimit)
		})?;
		let span = check_failure(caller, &inputs, 8, |cause| {
			matches!(
				cause,
				RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
			)
		})?;
		verify_eq!(caller.sources().slice(span)?, "barrier")?;
	}
	Ok(())
}

#[gtest]
fn bounded_procedure_repetitions_preserve_references_and_the_last_return() -> Result<()> {
	use quest_language::ssa::{InstructionKind, RepeatCount, Repetition};
	let original = compile(
		"def bump(mutable array[int,2] row, int delta)->int { row[0]+=delta; return row[0]; }
		def clear(mutable array[int,2] row){ row[0]=0; }
		input int i; array[int,2,2] a={{1,8},{11,18}};
		output int last=bump(a[i],1+1); clear(a[i]); output int after=a[i][0];",
	)?;
	let repeat = |bump, clear| {
		original.transform(|owner| -> Result<_> {
			let mut table = owner.program().clone();
			let calls = table
				.blocks
				.iter_mut()
				.filter(|b| b.region == table.entry)
				.flat_map(|b| &mut b.instructions)
				.filter_map(|item| match &mut item.kind {
					InstructionKind::Call { modifiers, .. } => Some(modifiers),
					_ => None,
				});
			for (call, count) in calls.zip([bump, clear]) {
				call.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(count)?);
			}
			Ok((
				table.verify_with_captures(owner.captures().clone(), CompileLimits::default())?,
				(),
			))
		})
	};
	verify_true!(repeat(0, 1).is_err())?;
	let mut work = None;
	for count in [1, 1_000_000] {
		let (caller, ()) = repeat(count, 0)?;
		let (_, report) = caller.optimize_classical(OptimizationLimits::default())?;
		verify_eq!(*work.get_or_insert(report.work), report.work)?;
	}
	for (bump, clear, i, last, after) in [(3, 0, 0, 7, 7), (2, 1, -1, 15, 0)] {
		let (caller, ()) = repeat(bump, clear)?;
		let (optimized, report) = caller.optimize_classical(OptimizationLimits::default())?;
		verify_gt!(report.constants_folded, 0)?;
		let limits = InterpreterLimits::default();
		let mut inputs = RunInputs::default();
		inputs.insert("i", integer(i)?)?;
		let before = direct::run(
			caller.verified().runnable().or_fail()?,
			&mut Recorder::default(),
			&inputs,
			limits,
		)?;
		let entry = optimized.verified().runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, limits)?;
		let result =
			direct::run_prepared(entry, &dispatch, &mut Recorder::default(), &inputs, limits)?;
		verify_eq!(result.outputs, before.outputs)?;
		verify_eq!(result.outputs.get("last"), Some(&integer(last)?))?;
		verify_eq!(result.outputs.get("after"), Some(&integer(after)?))?;
	}
	Ok(())
}

#[gtest]
fn a_missing_result_remains_ordered_between_measurement_and_reset() -> Result<()> {
	let original = compile(
		"def stop() -> int { end; } def via() -> int { return stop(); }
		 qubit q; bit b = measure q; int x = via(); reset q; output int answer = x + (1 + 2);",
	)?;
	let (optimized, report) = original.optimize_classical(OptimizationLimits::default())?;
	verify_gt!(report.constants_folded, 0)?;
	let run = InterpreterLimits::default();
	let mut site = None;
	for owner in [&original, &optimized] {
		let entry = owner.verified().runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, run)?;
		let error = direct::run_prepared(
			entry,
			&dispatch,
			&mut Recorder::default(),
			&RunInputs::default(),
			run,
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
		let span = *error.span.or_fail()?;
		verify_eq!(*site.get_or_insert(span), span)?;
	}
	Ok(())
}
