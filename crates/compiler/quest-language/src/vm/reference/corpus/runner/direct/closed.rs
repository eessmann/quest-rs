//! Refusal before effects and repeatable closed execution.
use super::*;
use direct::prepared::AdmissionEvent;

#[gtest]
fn closed_eligibility_preserves_table_and_reachability_checks() -> Result<()> {
	use crate::ssa::Terminator;
	let close = |verified: &VerifiedRoutineProgram| -> Result<_> {
		let dispatch = direct::prepared::prepare_dispatch(
			verified.runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		Ok(dispatch.close(
			InterpreterLimits::default(),
			usize::MAX,
			Observer::MATRIX,
			|_| {},
		))
	};
	for (text, why) in [
		(
			"input int count; qubit q; x q;",
			"collective runtime inputs",
		),
		(
			"qubit q; bool cond=true; if (cond) { x q; }",
			"collective classical control flow",
		),
		("qubit q; bit b=measure q;", "measurement"),
		("qubit q; reset q;", "reset"),
	] {
		let Some(error) = close(&source(text)?)?.err() else {
			return fail!("admitted {text}");
		};
		verify_true!(matches!(error.cause,RuntimeCause::Unsupported(reason) if reason==why))?;
	}
	for (body, allowed) in [
		("reset q;", true),
		("bit b=measure q;", false),
		("if (cond) { x q; }", false),
	] {
		let initial = source(&format!(
			"qubit q; bool cond=true; if (cond) {{ {body} }} else {{ h q; }}"
		))?;
		let mut table = initial.program().clone();
		let caller = table
			.blocks
			.iter_mut()
			.find(|b| matches!(b.terminator, Some(Terminator::Branch { .. })))
			.or_fail()?;
		let Some(Terminator::Branch {
			then_edge,
			else_edge,
			..
		}) = caller.terminator.take()
		else {
			return fail!("missing branch");
		};
		let from = caller.id;
		caller.terminator = Some(Terminator::Jump(else_edge));
		table
			.blocks
			.get_mut(then_edge.target.index())
			.or_fail()?
			.predecessors
			.retain(|id| *id != from);
		let dispatch = close(&table.verify(CompileLimits::default())?)?;
		verify_eq!(dispatch.is_ok(), allowed)?;
	}
	Ok(())
}

#[gtest]
fn closed_repeated_procedure_skips_only_identical_successes_before_a_shortfall() -> Result<()> {
	use crate::ssa::{InstructionKind, RepeatCount, Repetition};
	let program = source("def step(qubit a) { x a; } qubit q; step(q);")?;
	let prepare = |count| -> Result<_> {
		let mut table = program.program().clone();
		let modifiers = table
			.blocks
			.iter_mut()
			.flat_map(|b| &mut b.instructions)
			.find_map(|item| match &mut item.kind {
				InstructionKind::Call { modifiers, .. } => Some(modifiers),
				_ => None,
			})
			.or_fail()?;
		modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(count)?);
		let checked = table.verify(CompileLimits::default())?;
		Ok(direct::prepared::prepare_dispatch(
			checked.runnable().or_fail()?,
			InterpreterLimits::default(),
		)?)
	};
	// Five caller steps, five per invocation (enter, block, X, dispatch,
	// return). Skip only completed invocations, then locate the shortfall.
	let dispatch = prepare(3)?;
	for steps in 0..=20 {
		let limits = InterpreterLimits {
			steps,
			..Default::default()
		};
		let inputs = RunInputs::default();
		let open = dispatch.run_admitted(
			&mut Observer::default(),
			&dispatch.admit_inputs::<io::Error>(&inputs)?,
			limits,
		);
		let closed = dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {});
		if steps == 20 {
			verify_eq!(open?.steps, 20)?;
			verify_eq!(closed?.output().steps, 20)?;
		} else {
			let old = open.err().or_fail()?;
			let new = closed.err().or_fail()?;
			verify_true!(matches!(new.cause, RuntimeCause::StepLimit))?;
			verify_eq!(
				(new.block, new.instruction, new.span, new.context),
				(old.block, old.instruction, old.span, old.context)
			)?;
		}
	}
	let limits = InterpreterLimits {
		steps: usize::MAX,
		..Default::default()
	};
	let huge = prepare(usize::MAX)?
		.close(limits, usize::MAX, Observer::MATRIX, |_| {})
		.err()
		.or_fail()?;
	verify_true!(matches!(huge.cause, RuntimeCause::StepLimit))?;
	verify_eq!(huge.context.len(), 2)
}

#[gtest]
fn closed_mutation_changes_each_visit_and_replay_starts_fresh_after_interruption() -> Result<()> {
	use crate::ssa::{InstructionKind, RepeatCount, Repetition};
	let initial = source(
		"gate pulse a { h a; z a; }
		def step(qubit[2] q, mutable array[int,2] row) -> int {
			int n = row[0] % 2;
			pow(n) @ pulse q[n];
			row[0] += 1;
			return row[0];
		}
		array[int,2,2] data={{0,9},{7,8}};
		qubit[2] q; output int last=step(q,data[0]); output array[int,2] after=data[0];",
	)?;
	let mut table = initial.program().clone();
	let entry = table.entry;
	let modifiers = table
		.blocks
		.iter_mut()
		.filter(|b| b.region == entry)
		.flat_map(|b| &mut b.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Call { modifiers, .. } => Some(modifiers),
			_ => None,
		})
		.or_fail()?;
	modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(5)?);
	let checked =
		table.verify_with_captures(initial.captures().clone(), CompileLimits::default())?;
	let run = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
	let mut plan = dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {})?;
	verify_eq!(plan.output().outputs.get("last"), Some(&int(5)?))?;
	verify_eq!(
		plan.output().outputs.get("after"),
		Some(&ClassicalValue::Array(vec![int(5)?, int(9)?]))
	)?;
	verify_eq!(plan.prepared_routine_profiles(), 1)?;
	let mut interrupted = Observer {
		fail_gate: Some(3),
		..Default::default()
	};
	let error = plan.replay(&mut interrupted).err().or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::Backend(_)))?;
	verify_eq!(interrupted.gates, 3)?;
	verify_eq!(error.context.len(), 2)?;
	verify_true!(error.span.is_some())?;
	for _ in 0..2 {
		let mut backend = Observer::default();
		let mut result = None;
		let heap = allocation_counter::measure(|| result = Some(plan.replay(&mut backend)));
		result.or_fail()??;
		verify_eq!(heap.count_total, 0)?;
		verify_eq!(backend.gates, 4)?;
	}
	for steps in 0..plan.output().steps {
		let limit = InterpreterLimits { steps, ..limits };
		let open = direct::run(run, &mut Observer::default(), &RunInputs::default(), limit)
			.err()
			.or_fail()?;
		let closed = dispatch
			.close(limit, usize::MAX, Observer::MATRIX, |_| {})
			.err()
			.or_fail()?;
		verify_true!(matches!(closed.cause, RuntimeCause::StepLimit))?;
		verify_eq!(
			(
				closed.block,
				closed.instruction,
				closed.span,
				closed.context
			),
			(open.block, open.instruction, open.span, open.context)
		)?;
	}
	Ok(())
}

#[gtest]
fn closed_million_calls_keep_the_same_preparation_and_allocation_free_replay() -> Result<()> {
	let measure = |count: usize| -> Result<_> {
		let verified = source(&format!(
			"gate flip a {{ x a; }} qubit q; pow({count}) @ flip q;"
		))?;
		let run = verified.runnable().or_fail()?;
		let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
		let limits = InterpreterLimits {
			call_frames: 2,
			storage_bytes: direct::runtime_storage(run, 2).or_fail()?,
			steps: count.checked_add(11).or_fail()?,
		};
		for (limit, reason) in [
			(
				InterpreterLimits {
					call_frames: 1,
					..limits
				},
				"frames",
			),
			(
				InterpreterLimits {
					storage_bytes: limits.storage_bytes.checked_sub(1).or_fail()?,
					..limits
				},
				"storage",
			),
			(
				InterpreterLimits {
					steps: limits.steps.checked_sub(1).or_fail()?,
					..limits
				},
				"steps",
			),
		] {
			let mut observations = 0usize;
			let error = dispatch
				.close(limit, usize::MAX, Observer::MATRIX, |_| {
					observations = observations.saturating_add(1);
				})
				.err()
				.or_fail()?;
			verify_true!(matches!(
				(reason, error.cause),
				("frames", RuntimeCause::FrameLimit)
					| ("storage", RuntimeCause::StorageLimit)
					| ("steps", RuntimeCause::StepLimit)
			))?;
			verify_eq!(observations, 0)?;
		}
		let mut result = None;
		let mut observations = 0usize;
		let start = std::time::Instant::now();
		let allocation = allocation_counter::measure(|| {
			result = Some(dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {
				observations = observations.saturating_add(1);
			}));
		});
		let elapsed = start.elapsed();
		let mut plan = result.or_fail()??;
		verify_eq!(observations, 1)?;
		verify_eq!(plan.prepared_routine_profiles(), 1)?;
		verify_eq!(plan.output().steps, limits.steps)?;
		verify_le!(usize::try_from(allocation.bytes_max)?, plan.peak_bytes())?;
		verify_le!(
			usize::try_from(allocation.bytes_current)?,
			plan.retained_bytes()
		)?;
		eprintln!(
			"closed {count} setup {elapsed:?}, retained {}, peak {}, {allocation:?}",
			plan.retained_bytes(),
			plan.peak_bytes()
		);
		for pass in 0..2 {
			let mut backend = Observer::default();
			let mut result = None;
			let start = std::time::Instant::now();
			let heap = allocation_counter::measure(|| result = Some(plan.replay(&mut backend)));
			eprintln!(
				"closed {count} replay {pass} {:?}, {heap:?}",
				start.elapsed()
			);
			result.or_fail()??;
			verify_eq!(heap.count_total, 0)?;
			verify_eq!(backend.gates, count)?;
		}
		Ok((
			plan.retained_bytes(),
			plan.peak_bytes(),
			allocation.count_total,
			allocation.bytes_total,
			allocation.bytes_max,
			allocation.bytes_current,
		))
	};
	verify_eq!(measure(1)?, measure(1_000_000)?)
}

// The checked language requires distinctness even at zero power.
// The pre-promotion interpreter skipped that particular obligation.
#[gtest]
fn closed_zero_power_still_checks_bounds_then_aliases() -> Result<()> {
	for j in [1, 2] {
		let text = format!(
			"def pick(qubit[2] a, int i, int j) {{ pow(0) @ cx a[i],a[j]; }} qubit[2] q; pick(q,1,{j});"
		);
		let checked = source(&text)?;
		let limits = InterpreterLimits::default();
		let dispatch = direct::prepared::prepare_dispatch(checked.runnable().or_fail()?, limits)?;
		let error = dispatch
			.close(limits, usize::MAX, Observer::MATRIX, |_| {})
			.err()
			.or_fail()?;
		verify_true!(matches!(
			(j, error.cause),
			(1, RuntimeCause::Alias)
				| (
					2,
					RuntimeCause::Value(crate::classical::ValueError::Index {
						index: 2,
						length: 2
					})
				)
		))?;
		verify_eq!(error.context.len(), 2)?;
		verify_eq!(
			error.span.or_fail()?.range().start,
			text.find("pow(0)").or_fail()?
		)?;
	}
	Ok(())
}

#[gtest]
fn closed_matrix_support_is_checked_before_a_gate_or_barrier() -> Result<()> {
	use crate::{
		GateKind, MatrixPolicy, NumericalOperator, QuantumPayload,
		ssa::{Captures, InstructionKind},
	};
	let original = source("qubit[3] q; h q[0]; barrier; ccx q[2],q[0],q[1]; barrier q[1],q[0];")?;
	let mut table = original.program().clone();
	let item = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find(|x| {
			matches!(
				x.kind,
				InstructionKind::Gate {
					gate: GateKind::Ccx,
					..
				}
			)
		})
		.or_fail()?;
	item.kind = InstructionKind::Payload { capture: 7 };
	let bank = Captures {
		quantum: std::sync::Arc::new(
			[(
				7,
				QuantumPayload::Matrix {
					matrix: NumericalOperator::from_fn(2, MatrixPolicy::default(), |r, c| {
						f64::from(r == c).into()
					})?,
					control_states: vec![false, true].into(),
				},
			)]
			.into(),
		),
		..Default::default()
	};
	let program = table.verify_with_captures(bank, CompileLimits::default())?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let refusal = dispatch
		.close(limits, usize::MAX, Observer::MATRIX, |_| {})
		.err()
		.or_fail()?;
	verify_true!(matches!(refusal.cause, RuntimeCause::Unsupported("matrix")))?;
	let mut shapes = vec![];
	let mut closed = dispatch.close(limits, usize::MAX, Effects::<true, false>::MATRIX, |op| {
		if let direct::prepared::ProfileOperation::Matrix(_, signs) = op {
			shapes.push(signs.values().collect::<Vec<_>>());
		}
	})?;
	verify_eq!(shapes, [vec![false, true]])?;
	verify_eq!(closed.matrices().len(), 1)?;
	let mut wires = vec![];
	let observed = dispatch.close_observed(
		limits,
		usize::MAX,
		Effects::<true, false>::MATRIX,
		|event| {
			match event {
				AdmissionEvent::Payload(operands) => wires.push(("matrix", operands.to_vec())),
				AdmissionEvent::Barrier(operands) => wires.push(("barrier", operands.to_vec())),
				_ => {}
			}
			std::ops::ControlFlow::Continue(())
		},
	)?;
	verify_eq!(observed.output(), closed.output())?;
	verify_eq!(
		wires,
		[
			("barrier", Vec::<usize>::new()),
			("matrix", vec![2, 0, 1]),
			("barrier", vec![1, 0])
		]
	)?;
	let mut backend = Effects::default();
	closed.replay(&mut backend)?;
	verify_eq!(backend.seen, ["gate", "all", "matrix", "pair"])
}

#[gtest]
fn closed_dynamic_zero_omits_a_reachable_matrix_without_weakening_open_requirements() -> Result<()>
{
	use crate::{
		GateKind, MatrixPolicy, NumericalOperator, QuantumPayload,
		ssa::{Captures, InstructionKind as K},
	};
	let source =
		source("def apply(qubit a) { z a; } qubit q; uint[64] n=0; pow(n) @ x q; apply(q); h q;")?;
	let mut table = source.program().clone();
	let power = table
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.find_map(|item| match &item.kind {
			K::Gate {
				gate: GateKind::X,
				modifiers,
				..
			} => Some(modifiers.repeat.clone()),
			_ => None,
		})
		.or_fail()?;
	for item in table.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
		match &mut item.kind {
			K::Call { modifiers, .. } => modifiers.repeat = power.clone(),
			K::Gate {
				gate: GateKind::Z, ..
			} => item.kind = K::Payload { capture: 4 },
			_ => {}
		}
	}
	let bank = Captures {
		quantum: std::sync::Arc::new(
			[(
				4,
				QuantumPayload::Matrix {
					matrix: NumericalOperator::from_fn(2, MatrixPolicy::default(), |r, c| {
						f64::from(r == c).into()
					})?,
					control_states: vec![].into(),
				},
			)]
			.into(),
		),
		..Default::default()
	};
	let checked = table.verify_with_captures(bank, CompileLimits::default())?;
	verify_true!(checked.requirements().matrix())?;
	let run = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
	let mut observer = Observer::default();
	let rejected =
		direct::run_prepared(run, &dispatch, &mut observer, &RunInputs::default(), limits)
			.err()
			.or_fail()?;
	verify_true!(matches!(
		rejected.cause,
		RuntimeCause::Unsupported("matrix")
	))?;
	verify_eq!(observer.gates, 0)?;
	let mut closed = dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {})?;
	verify_eq!(closed.matrices().len(), 0)?;
	closed.replay(&mut observer)?;
	verify_eq!(observer.gates, 1)
}

#[gtest]
fn closed_jump_cycle_reaches_the_same_first_shortfall() -> Result<()> {
	use crate::ssa::Terminator;
	let original = source("qubit q; bool again=true; while (again) { x q; }")?;
	let mut table = original.program().clone();
	let header = table
		.blocks
		.iter_mut()
		.find(|block| matches!(block.terminator, Some(Terminator::Branch { .. })))
		.or_fail()?;
	let Some(Terminator::Branch {
		then_edge,
		else_edge,
		..
	}) = header.terminator.take()
	else {
		return fail!("expected loop header");
	};
	let from = header.id;
	header.terminator = Some(Terminator::Jump(then_edge));
	table
		.blocks
		.get_mut(else_edge.target.index())
		.or_fail()?
		.predecessors
		.retain(|id| *id != from);
	let checked = table.verify(CompileLimits::default())?;
	let run = checked.runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
	for steps in 1..=32 {
		let limits = InterpreterLimits {
			steps,
			..Default::default()
		};
		let open = direct::run(run, &mut Observer::default(), &RunInputs::default(), limits)
			.err()
			.or_fail()?;
		let closed = dispatch
			.close(limits, usize::MAX, Observer::MATRIX, |_| {})
			.err()
			.or_fail()?;
		verify_true!(matches!(closed.cause, RuntimeCause::StepLimit))?;
		verify_eq!(
			(
				closed.block,
				closed.instruction,
				closed.span,
				closed.context
			),
			(open.block, open.instruction, open.span, open.context)
		)?;
	}
	Ok(())
}

#[gtest]
fn closed_forwarded_references_check_every_bound_before_overlap() -> Result<()> {
	for j in [0, 1, 2] {
		let text = format!(
			"def add(mutable array[int,2] a, readonly array[int,2] b) {{ a[0]+=b[1]; }}
			def relay(mutable array[int,2,2] values, int i, int j) {{ add(values[i],values[j]); }}
			array[int,2,2] data={{{{1,2}},{{3,4}}}}; relay(data,0,{j}); output int sum=data[0,0];"
		);
		let verified = source(&text)?;
		let run = verified.runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
		let mut selected = vec![];
		let result = dispatch.close_observed(limits, usize::MAX, Observer::MATRIX, |event| {
			if let AdmissionEvent::ProcedureReference { slot, start, len } = event {
				selected.push((slot, start, len));
			}
			std::ops::ControlFlow::Continue(())
		});
		if j == 1 {
			let mut closed = result?;
			let data = verified
				.program()
				.slots
				.iter()
				.find(|s| s.name == "data")
				.or_fail()?
				.id
				.index();
			verify_eq!(selected, [(data, 0, 4), (data, 0, 2), (data, 2, 2)])?;
			verify_eq!(closed.output().outputs.get("sum"), Some(&int(5)?))?;
			closed.replay(&mut Observer::default())?;
		} else {
			let error = result.err().or_fail()?;
			verify_true!(matches!(
				(j, error.cause),
				(0, RuntimeCause::Alias)
					| (
						2,
						RuntimeCause::Value(crate::classical::ValueError::Index {
							index: 2,
							length: 2
						})
					)
			))?;
			verify_eq!(error.context.len(), 2)?;
			verify_eq!(
				error.span.or_fail()?.range().start,
				text.find("add(values").or_fail()?
			)?;
		}
	}
	Ok(())
}
