use super::Editor;
use crate::{Constructed, Program};
use googletest::prelude::*;
use quest_language::{
	GateKind as G,
	semantic::CompileLimits,
	ssa::{
		BlockHandle,
		linear::{InstructionKind as K, VerifiedProgram},
	},
};

fn compile(text: &str) -> Result<VerifiedProgram> {
	let limits = CompileLimits::default();
	let source = Program::<Constructed>::parse(text, "edit.qasm")?.verify()?;
	Ok(source.ssa().clone().into_linear(limits)?.verify(limits)?)
}

fn gates(source: &VerifiedProgram) -> Result<(BlockHandle, Vec<usize>)> {
	let block = source
		.blocks()
		.iter()
		.find(|b| {
			b.instructions
				.iter()
				.any(|op| matches!(op.kind, K::Gate { .. }))
		})
		.or_fail()?;
	let positions = block
		.instructions
		.iter()
		.enumerate()
		.filter_map(|(n, op)| matches!(op.kind, K::Gate { .. }).then_some(n))
		.collect();
	Ok((source.block_handle(block.id).or_fail()?, positions))
}

fn editor(source: &VerifiedProgram) -> Result<Editor<'_>> {
	Ok(Editor::new(
		source,
		&[],
		CompileLimits::default(),
		1_000_000,
	)?)
}

#[gtest]
fn static_gate_interfaces_preserve_signed_controls_and_exclude_checked_operands() -> Result<()> {
	let source = compile(
		"qubit[3] q; input int i; negctrl @ cx q[2],q[0],q[1]; x q[i]; s q[1]; h q; pow(2) @ z q[0];",
	)?;
	let (block, positions) = gates(&source)?;
	let &[controlled, checked, scalar, broadcast, power] = positions.as_slice() else {
		return fail!("expected five gates");
	};
	let mut edit = editor(&source)?;
	let view = edit.block(block)?;
	let cx = view.gate(controlled).or_fail()?;
	verify_eq!(cx.gate, G::X)?;
	verify_eq!(&cx.controls, &vec![false, true])?;
	verify_eq!(
		cx.wires.iter().map(|wire| wire.index).collect::<Vec<_>>(),
		vec![2, 0, 1]
	)?;
	verify_eq!(
		cx.span,
		source
			.block(block)
			.or_fail()?
			.instructions
			.get(controlled)
			.or_fail()?
			.span
	)?;
	verify_eq!(
		view.gate(scalar).or_fail()?.wires.first().or_fail()?.index,
		1
	)?;
	for position in [checked, broadcast, power] {
		verify_true!(view.gate(position).is_none())?;
	}
	Ok(())
}

#[gtest]
fn deleting_inverse_gates_forwards_all_results_past_a_disjoint_gate_and_preserves_effects()
-> Result<()> {
	let source = compile(
		"qubit[3] q; input int i; cx q[2],q[1]; h q[0]; cx q[2],q[1]; x q[i]; bit b=measure q[1]; reset q[2];",
	)?;
	let (block, positions) = gates(&source)?;
	let &[first, middle, last, _] = positions.as_slice() else {
		return fail!("expected four gates");
	};
	let original = source.block(block).or_fail()?;
	let edit = super::Window {
		block,
		positions: vec![first, last],
		replacement: super::Replacement::Gates(vec![]),
		interface: None,
	};
	let result = editor(&source)?.apply(vec![edit])?;
	let [rewrite] = result.rewrites.as_slice() else {
		return fail!("missing deletion report");
	};
	verify_eq!(
		rewrite
			.inputs
			.iter()
			.map(|o| o.instruction)
			.collect::<Vec<_>>(),
		vec![first, last]
	)?;
	verify_true!(
		rewrite
			.inputs
			.iter()
			.all(|o| o.block == block.id() && o.span.is_some())
	)?;
	verify_true!(rewrite.outputs.is_empty())?;
	verify_false!(result.program.block(block).is_some())?;
	let updated = result.program.blocks().first().or_fail()?;
	let gate = original.instructions.get(middle).or_fail()?;
	verify_true!(updated.instructions.contains(gate))?;
	let ordered = |block: &quest_language::ssa::linear::Block| {
		block
			.instructions
			.iter()
			.filter(|item| item.order.is_some())
			.cloned()
			.collect::<Vec<_>>()
	};
	verify_eq!(ordered(original), ordered(updated))?;
	verify_eq!(&original.terminator, &updated.terminator)?;
	verify_eq!(
		updated
			.instructions
			.iter()
			.filter(|op| matches!(op.kind, K::Gate { .. }))
			.count(),
		2
	)
}

#[gtest]
fn selection_cannot_cross_a_dependency_effect_call_or_block_boundary() -> Result<()> {
	let source = compile(
		"def turn(qubit a) { s a; } qubit a; qubit b; h a; x a; h a; reset b; h a; turn(b); h a;",
	)?;
	let block = source
		.blocks()
		.iter()
		.max_by_key(|b| b.instructions.len())
		.or_fail()?;
	let handle = source.block_handle(block.id).or_fail()?;
	let positions = block
		.instructions
		.iter()
		.enumerate()
		.filter_map(|(i, op)| matches!(op.kind, K::Gate { gate: G::H, .. }).then_some(i))
		.collect::<Vec<_>>();
	let &[first, after_x, after_reset, after_call] = positions.as_slice() else {
		return fail!("expected four Hadamards");
	};
	let delete = |positions| super::Window {
		block: handle,
		positions,
		replacement: super::Replacement::Gates(vec![]),
		interface: None,
	};
	for selection in [
		vec![],
		vec![first, after_x],
		vec![after_x, after_reset],
		vec![after_reset, after_call],
		vec![first, first],
		vec![after_call, first],
		vec![usize::MAX],
	] {
		verify_true!(editor(&source)?.apply(vec![delete(selection)]).is_err())?;
	}
	verify_true!(
		editor(&source)?
			.apply(vec![delete(vec![first]), delete(vec![first])])
			.is_err()
	)?;
	let newer = source
		.clone()
		.into_unverified()
		.verify(CompileLimits::default())?;
	verify_true!(editor(&newer)?.apply(vec![delete(vec![first])]).is_err())
}

#[gtest]
fn every_replacement_result_uses_report_order_without_reordering_controls_or_phase() -> Result<()> {
	let source =
		compile("qubit[3] q; negctrl @ rz(0.5) q[2],q[0]; gphase(0.125); inv @ cx q[2],q[0];")?;
	let (block, positions) = gates(&source)?;
	let &[first, phase, last] = positions.as_slice() else {
		return fail!("expected three gates");
	};
	let mut edit = editor(&source)?;
	let view = edit.block(block)?;
	let replacement = positions
		.iter()
		.map(|&i| view.gate(i).cloned().or_fail())
		.collect::<Result<Vec<_>>>()?;
	let mut interface = replacement.first().or_fail()?.wires.clone();
	interface.reverse();
	let result = edit.apply(vec![super::Window {
		block,
		positions,
		replacement: super::Replacement::Gates(replacement),
		interface: Some(interface),
	}])?;
	let [rewrite] = result.rewrites.as_slice() else {
		return fail!("missing report");
	};
	let raw = result.program.blocks().first().or_fail()?;
	let original = source.block(block).or_fail()?;
	let mut expected = Vec::new();
	let (_, emitted) = gates(&result.program)?;
	for (index, &offset) in [first, phase, last].into_iter().zip(&emitted) {
		let gate = raw.instructions.get(offset).or_fail()?;
		let old = original.instructions.get(index).or_fail()?;
		verify_eq!(gate.span, old.span)?;
		for id in gate
			.linear_definitions()
			.collect::<Vec<_>>()
			.into_iter()
			.rev()
		{
			verify_false!(
				original
					.instructions
					.iter()
					.flat_map(super::Instruction::linear_definitions)
					.any(|prior| prior == id)
			)?;
			expected.push(id);
		}
	}
	verify_eq!(expected.len(), 4)?;
	verify_eq!(&rewrite.outputs, &expected)?;
	let &[first, phase, _] = emitted.as_slice() else {
		return fail!("expected three replacements");
	};
	let updated = editor(&result.program)?.block(result.program.block_handle(raw.id).or_fail()?)?;
	verify_eq!(&updated.gate(first).or_fail()?.controls, &vec![false])?;
	verify_eq!(
		updated
			.gate(first)
			.or_fail()?
			.wires
			.first()
			.or_fail()?
			.index,
		2
	)?;
	verify_eq!(updated.gate(phase).or_fail()?.gate, G::GlobalPhase)?;
	verify_eq!(
		&updated.gate(phase).or_fail()?.parameters,
		&vec![0.125f64.to_bits()]
	)
}

#[gtest]
fn a_replacement_can_span_distinct_static_takes_without_changing_the_next_reset() -> Result<()> {
	// A valid input can put and retake between two gates. Use a whole-register
	// barrier to split the takes, then remove only the barrier before verification.
	let mut raw = compile("qubit[3] q; h q[0]; barrier q; x q[2]; reset q[1];")?.into_unverified();
	let instructions = &mut raw.blocks.first_mut().or_fail()?.instructions;
	let index = instructions
		.iter()
		.position(|op| matches!(op.kind, K::Barrier { .. }))
		.or_fail()?;
	let barrier = instructions.remove(index);
	for operand in instructions
		.iter_mut()
		.flat_map(|item| &mut item.linear_operands)
	{
		if *operand == barrier.linear_results.first().or_fail()?.id {
			*operand = *barrier.linear_operands.first().or_fail()?;
		}
	}
	let source = raw.verify(CompileLimits::default())?;
	let (block, positions) = gates(&source)?;
	let mut edit = editor(&source)?;
	let view = edit.block(block)?;
	let replacement = positions
		.iter()
		.map(|&i| view.gate(i).cloned().or_fail())
		.collect::<Result<Vec<_>>>()?;
	let result = edit.apply(vec![super::Window {
		block,
		positions,
		replacement: super::Replacement::Gates(replacement),
		interface: None,
	}])?;
	let (handle, emitted) = gates(&result.program)?;
	let view = editor(&result.program)?.block(handle)?;
	let mut wires = Vec::new();
	for index in emitted {
		wires.push(view.gate(index).or_fail()?.wires.first().or_fail()?.index);
	}
	let reset = result
		.program
		.block(handle)
		.or_fail()?
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Reset))
		.or_fail()?;
	wires.push(
		view.wire(*reset.linear_operands.first().or_fail()?)
			.or_fail()?
			.index,
	);
	verify_eq!(wires, vec![0, 2, 1])
}

#[gtest]
fn a_target_call_uses_the_declared_interface_and_leaves_unrelated_qubits_whole() -> Result<()> {
	let source = compile(
		"qubit[3] q; qubit[2] r; h r[0]; x q[1]; cx q[2],q[0]; h q[0]; reset q[1]; reset r[0];",
	)?;
	let (block, positions) = gates(&source)?;
	let &[_, _, first, second] = positions.as_slice() else {
		return fail!("expected four gates");
	};
	let mut edit = editor(&source)?;
	let interface = edit.block(block)?.gate(first).or_fail()?.wires.clone();
	let result = edit.apply(vec![super::Window {
		block,
		positions: vec![first, second],
		interface: Some(interface.clone()),
		replacement: super::Replacement::Oracle(42),
	}])?;
	let program = &result.program;
	verify_true!(program.reachable_oracles().contains(&42))?;
	verify_true!(
		program
			.program()
			.clone()
			.verify(CompileLimits::default())
			.is_err()
	)?;
	let caller = program.blocks().first().or_fail()?;
	let view = editor(program)?.block(program.block_handle(caller.id).or_fail()?)?;
	let call = caller
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Call { .. }))
		.or_fail()?;
	let wires = call
		.linear_operands
		.iter()
		.map(|&id| view.wire(id).or_fail())
		.collect::<Result<Vec<_>>>()?;
	verify_eq!(wires, interface)?;
	verify_eq!(
		&result.rewrites.first().or_fail()?.outputs,
		&call.linear_definitions().collect::<Vec<_>>()
	)?;
	let resets = caller
		.instructions
		.iter()
		.filter(|op| matches!(op.kind, K::Reset))
		.flat_map(|op| &op.linear_operands)
		.map(|&id| view.wire(id).or_fail())
		.collect::<Result<Vec<_>>>()?;
	verify_eq!(
		resets.iter().map(|w| w.index).collect::<Vec<_>>(),
		vec![1, 0]
	)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Bounded unit complex amplitudes in a one-qubit test"
)]
fn editing_a_loop_preserves_phase_and_classical_output_at_the_exit() -> Result<()> {
	use num_complex::Complex64 as C;
	use quest_language::vm::{GateRequest, QuantumBackend, RunInputs, linear::Interpreter};
	struct State([C; 2]);
	impl QuantumBackend for State {
		type Error = crate::Error;
		fn apply_gate(&mut self, gate: GateRequest<'_>) -> crate::Result<()> {
			let [a, b] = self.0;
			self.0 = match (gate.gate, gate.parameters, gate.targets) {
				(G::X, [], [0]) => [b, a],
				(G::GlobalPhase, [radians], []) => self.0.map(|v| v * C::from_polar(1.0, *radians)),
				_ => return Err(crate::Error::InvalidId),
			};
			Ok(())
		}
		fn measure(&mut self, _: usize) -> crate::Result<bool> {
			Err(crate::Error::InvalidId)
		}
		fn reset(&mut self, _: usize) -> crate::Result<()> {
			Err(crate::Error::InvalidId)
		}
		fn barrier(&mut self, _: &[usize]) -> crate::Result<()> {
			Err(crate::Error::InvalidId)
		}
	}
	let source =
		compile("qubit q; output int i=0; while(i<3) { x q; x q; gphase(0.125); x q; i+=1; }")?;
	let (block, positions) = gates(&source)?;
	let &[first, second, phase, last] = positions.as_slice() else {
		return fail!("expected four gates");
	};
	let mut edit = editor(&source)?;
	let view = edit.block(block)?;
	let keep = vec![
		view.gate(phase).or_fail()?.clone(),
		view.gate(last).or_fail()?.clone(),
	];
	let plan = |positions, gates| super::Window {
		block,
		positions,
		replacement: super::Replacement::Gates(gates),
		interface: None,
	};
	let result = edit.apply(vec![
		plan(vec![first, second], vec![]),
		plan(vec![phase, last], keep),
	])?;
	let [_, rewrite] = result.rewrites.as_slice() else {
		return fail!("expected two reports");
	};
	let exit = result.program.blocks().get(block.id().index()).or_fail()?;
	verify_eq!(exit.linear_outputs.first(), rewrite.outputs.first())?;
	for initial in [[C::ONE, C::ZERO], [C::ZERO, C::ONE]] {
		let run = |program| -> Result<_> {
			let mut state = State(initial);
			let output =
				Interpreter::default().run(program, &mut state, &RunInputs::default(), &[])?;
			Ok((output.outputs, state.0))
		};
		let before = run(&source)?;
		let after = run(&result.program)?;
		verify_eq!(&before, &after)?;
		let [a, b] = initial;

		for (actual, ideal) in after.1.into_iter().zip([b, a]) {
			verify_that!(
				(actual - ideal * C::from_polar(1.0, 0.375)).norm(),
				le(1.0e-13)
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn edit_limits_bound_both_unchanged_and_verified_candidates() -> Result<()> {
	let source = compile("def shift(qubit a, qubit b) { cx b,a; } qubit[2] q; shift(q[0],q[1]);")?;
	let (block, positions) = gates(&source)?;
	let gate = editor(&source)?
		.block(block)?
		.gate(*positions.first().or_fail()?)
		.or_fail()?
		.clone();
	let run = |limits, work| -> Result<_> {
		let window = super::Window {
			block,
			positions: positions.clone(),
			replacement: super::Replacement::Gates(vec![gate.clone()]),
			interface: None,
		};
		Ok(Editor::new(&source, &[], limits, work)?.apply(vec![window])?)
	};
	let limits = CompileLimits::default();
	let admitted = run(limits, 1_000_000)?;
	verify_eq!(admitted.rewrites.first().or_fail()?.outputs.len(), 2)?;
	run(limits, admitted.work)?;
	verify_true!(run(limits, admitted.work.saturating_sub(1)).is_err())?;
	let mut lo = 0usize;
	let mut hi = limits.storage_bytes;
	while hi.saturating_sub(lo) > 1 {
		let mid = lo.midpoint(hi);
		if run(
			CompileLimits {
				storage_bytes: mid,
				..limits
			},
			admitted.work,
		)
		.is_ok()
		{
			hi = mid;
		} else {
			lo = mid;
		}
	}
	run(
		CompileLimits {
			storage_bytes: hi,
			..limits
		},
		admitted.work,
	)?;
	verify_true!(
		run(
			CompileLimits {
				storage_bytes: lo,
				..limits
			},
			admitted.work
		)
		.is_err()
	)?;
	verify_eq!(
		editor(&source)?.apply(Vec::new())?.program.snapshot(),
		source.snapshot()
	)?;
	let short = CompileLimits {
		blocks: 0,
		..limits
	};
	verify_true!(
		Editor::new(&source, &[], short, 1_000_000)?
			.apply(Vec::new())
			.is_err()
	)
}

#[gtest]
fn a_candidate_must_use_selected_wires_and_the_actual_parameter_bits() -> Result<()> {
	let source = compile("qubit[3] q; negctrl @ rz(0.25) q[2],q[0]; x q[1];")?;
	let (block, positions) = gates(&source)?;
	let &[first, second] = positions.as_slice() else {
		return fail!("expected a rotation and a spectator");
	};
	let view = editor(&source)?.block(block)?;
	let rotation = view.gate(first).or_fail()?;
	let mut repeated = rotation.clone();
	*repeated.wires.last_mut().or_fail()? = *rotation.wires.first().or_fail()?;
	let mut malformed = rotation.clone();
	malformed.controls.clear();
	let mut wrong_angle = rotation.clone();
	wrong_angle.parameters = vec![0.5f64.to_bits()];
	for gate in [
		repeated,
		malformed,
		view.gate(second).or_fail()?.clone(),
		wrong_angle,
	] {
		let plan = super::Window {
			block,
			positions: vec![first],
			replacement: super::Replacement::Gates(vec![gate]),
			interface: None,
		};
		verify_true!(editor(&source)?.apply(vec![plan]).is_err())?;
	}
	Ok(())
}
