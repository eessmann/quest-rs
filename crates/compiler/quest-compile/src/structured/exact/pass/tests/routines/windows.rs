//! Observe the same binding-block view and edit contract as compiler workers.
use super::*;
use crate::structured::edit::{Editor, Replacement, Window};
use quest_language::ssa::{BlockHandle, RoutineBody, VerifiedRoutineProgram};

#[gtest]
fn adjacent_instructions_stay_on_their_own_side_of_phase_and_barrier_checks() -> Result<()> {
	let original = compile(
		"gate step a { x a; x a; h a; gphase(0.25); gphase(0.5); h a; } gate stop a { x a; barrier a; x a; } qubit q; step q;",
	)?;
	let (after, report) = original.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(
		(
			report.before_gates,
			report.after_gates,
			report.inverse_pairs
		),
		(8, 6, 1)
	)?;
	let [edit] = report.rewrites.as_slice() else {
		return fail!("expected one source edit");
	};
	let body = after
		.verified()
		.program()
		.routines
		.iter()
		.find_map(|row| match &row.body {
			RoutineBody::Coherent(body) if row.name == "step" => Some(body),
			_ => None,
		})
		.or_fail()?;
	verify_eq!(body.phase_before(1).len(), 2)?;
	verify_eq!(
		edit.inputs
			.iter()
			.map(|i| i.instruction)
			.collect::<Vec<_>>(),
		[0, 1, 2]
	)?;
	for input in &edit.inputs {
		verify_eq!(Some(input.block), body.bindings)?;
		let source = after.sources().slice(input.span.or_fail()?)?;
		verify_true!(source.starts_with(if input.instruction == 2 { "h" } else { "x" }))?;
	}
	let (same, again) = after.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(again.claim().kind(), PassClaim::Unchanged)?;
	verify_eq!(same.verified().snapshot(), after.verified().snapshot())
}

fn definition(source: &Invocation, name: &str) -> Result<BlockHandle> {
	let owner = source.verified();
	let id = owner
		.program()
		.routines
		.iter()
		.find_map(|row| match &row.body {
			RoutineBody::Coherent(body) if row.name == name => body.bindings,
			_ => None,
		})
		.or_fail()?;
	owner.block_handle(id).or_fail()
}
fn editor(source: &Invocation) -> Result<Editor<'_, VerifiedRoutineProgram>> {
	Ok(Editor::literals(
		source.verified(),
		source.edit_limits(CompileLimits::default())?,
		1_000_000,
	)?)
}

#[gtest]
fn expansion_and_second_edit_preserve_control_order_and_every_reported_result() -> Result<()> {
	use quest_language::{
		GateKind,
		quantum::ControlState::{One, Zero},
		ssa::CoherentOperation,
	};
	use quest_math::Control;
	let original = compile(
		"gate test d,c,b,a { negctrl @ ctrl @ inv @ cx d,c,b,a; } qubit[4] q; test q[3],q[2],q[1],q[0];",
	)?;
	let block = definition(&original, "test")?;
	let mut edit = editor(&original)?;
	let input = edit.block(block)?.gate(0).or_fail()?.clone();
	let mut reversed = input.wires.clone();
	reversed.reverse();
	let expanded = edit.apply(vec![Window {
		block,
		positions: vec![0],
		interface: Some(reversed),
		replacement: Replacement::Gates(vec![input.clone(); 3]),
	}])?;
	let (triple, rewrites) =
		original.transform(|_| Ok::<_, crate::Error>((expanded.program, expanded.rewrites)))?;
	let handle = definition(&triple, "test")?;
	verify_true!(editor(&triple)?.block(block).is_err())?;
	let gates = triple
		.verified()
		.static_gates(handle, &mut CompileLimits::default())?
		.or_fail()?;
	verify_eq!(gates.len(), 3)?;
	let mut outputs = vec![];
	for gate in gates {
		let item = gate.or_fail()?.item;
		verify_true!(matches!(
			item.operation,
			CoherentOperation::Gate {
				gate: GateKind::Cx,
				..
			}
		))?;
		verify_true!(item.modifiers.adjoint)?;
		verify_eq!(item.modifiers.controls, [Zero, One])?;
		let [intrinsic, target, first, second] = item.linear_results.as_slice() else {
			return fail!("missing results");
		};
		outputs.extend([target.id, intrinsic.id, second.id, first.id]);
	}
	verify_eq!(rewrites.first().or_fail()?.outputs, outputs)?;
	let (once, report) = triple.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!((report.before_gates, report.after_gates), (3, 1))?;
	let rewrite = report.rewrites.first().or_fail()?;
	verify_eq!(rewrite.outputs.len(), 4)?;
	verify_eq!(
		rewrite
			.inputs
			.iter()
			.map(|o| o.instruction)
			.collect::<Vec<_>>(),
		[0, 1, 2]
	)?;
	verify_true!(
		rewrite
			.inputs
			.iter()
			.all(|o| o.span == input.span && o.block == block.id())
	)?;
	let expected = Sequence {
		qubits: 4,
		operations: vec![Operation {
			gate: Gate::X,
			targets: vec![0],
			controls: vec![
				Control {
					qubit: 3,
					positive: false,
				},
				Control {
					qubit: 2,
					positive: true,
				},
				Control {
					qubit: 1,
					positive: true,
				},
			],
		}],
	};
	for caller in [&original, &triple, &once] {
		replay(caller, &RunInputs::default(), &expected)?;
	}
	Ok(())
}

#[gtest]
fn captured_sign_bit_and_converted_literal_belong_to_the_selected_gate() -> Result<()> {
	use quest_language::classical::{FloatWidth, ScalarValue};
	let source = SourceSnapshot::new(
		SourceId::new(1),
		"radians.qasm",
		"gate angles a,b { negctrl @ rz(0.25) a,b; inv @ rx(1) a; } qubit a; qubit b; angles a,b;",
	);
	let mut tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	tokens
		.iter_mut()
		.find(|t| matches!(t.kind, syntax::TokenKind::Number(_)))
		.or_fail()?
		.kind = syntax::TokenKind::Capture(0);
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	let caller = template.bind(
		&Captures {
			scalars: [ScalarValue::floating(FloatWidth::F64, -0.0)?].into(),
			..Default::default()
		},
		&[],
	)?;
	let owner = caller.verified();
	let block = definition(&caller, "angles")?;
	let limits = caller.edit_limits(CompileLimits::default())?;
	let bound = || Editor::bound(owner, limits, 1_000_000);
	let view = bound()?.block(block)?;
	let rz = view.gate(0).or_fail()?.clone();
	let rx = view.gate(1).or_fail()?.clone();
	verify_eq!(rz.parameters, [(-0.0f64).to_bits()])?;
	verify_eq!(rx.parameters, [1f64.to_bits()])?;
	verify_true!(editor(&caller)?.block(block)?.gate(0).is_none())?;
	let window = |gate| Window {
		block,
		positions: vec![0],
		interface: None,
		replacement: Replacement::Gates(vec![gate]),
	};
	// The immutable input already consumes more than this limit even
	// before the first planning view or replacement.
	let short = CompileLimits {
		storage_bytes: owner.retained_bytes().saturating_sub(1),
		..limits
	};
	verify_true!(Editor::bound(owner, short, 1_000_000).is_err())?;
	let mut changed = rz.clone();
	changed.parameters = vec![0f64.to_bits()];
	verify_true!(bound()?.apply(vec![window(changed)]).is_err())?;
	verify_true!(bound()?.apply(vec![window(rx)]).is_err())?;
	let mut duplicated = rz.clone();
	*duplicated.wires.last_mut().or_fail()? = *rz.wires.first().or_fail()?;
	verify_true!(bound()?.apply(vec![window(duplicated)]).is_err())?;
	let mut incomplete = window(rz.clone());
	incomplete.interface = Some(vec![*rz.wires.first().or_fail()?]);
	verify_true!(bound()?.apply(vec![incomplete]).is_err())?;
	let fresh = bound()?.apply(vec![window(rz.clone())])?;
	verify_true!(
		Editor::bound(&fresh.program, limits, 1_000_000)?
			.apply(vec![window(rz)])
			.is_err()
	)?;
	verify_eq!(fresh.rewrites.first().or_fail()?.outputs.len(), 2)?;
	verify_eq!(
		fresh
			.program
			.captures()
			.scalars
			.first()
			.or_fail()?
			.to_f64()?
			.to_bits(),
		(-0f64).to_bits()
	)
}

#[gtest]
fn unbound_rotations_keep_their_locations_and_stop_even_disjoint_edits() -> Result<()> {
	use crate::structured::edit::Item;
	use quest_language::GateKind::{Rx, Ry, Rz};
	let caller = compile(
		"gate spin(t) a,b { h b; rz(t) a; h b; pow(2) @ ry(0.5) b; rx(0.25) a[int(t)]; } qubit[2] q; spin(0.0) q[0],q[1]; rz(0.125) q;",
	)?;
	let block = definition(&caller, "spin")?;
	let view = editor(&caller)?.block(block)?;
	let mut unresolved = vec![];
	for (position, item) in view.items() {
		if let Item::Unbound { gate, span } = item {
			unresolved.push((position, *gate, caller.sources().slice(span.or_fail()?)?));
		}
	}
	verify_eq!(unresolved, [(1, Rz, "rz"), (3, Ry, "pow"), (4, Rx, "rx")])?;
	let window = |positions| Window {
		block,
		positions,
		interface: None,
		replacement: Replacement::Gates(vec![]),
	};
	for indices in [
		vec![0, 2],
		vec![1],
		vec![3],
		vec![4],
		vec![2, 0],
		vec![2, 2],
		vec![],
	] {
		verify_true!(editor(&caller)?.apply(vec![window(indices)]).is_err())?;
	}
	verify_true!(
		editor(&caller)?
			.apply(vec![window(vec![0]), window(vec![0])])
			.is_err()
	)?;
	let (unchanged, report) = caller.optimize_quantum(StructuredQuantumOptions::default())?;
	verify_eq!(report.claim().kind(), PassClaim::Unchanged)?;
	verify_eq!(
		unchanged.verified().snapshot(),
		caller.verified().snapshot()
	)
}

#[gtest]
fn a_scalar_binding_alone_does_not_make_an_opaque_phase_a_source_occurrence() -> Result<()> {
	use quest_language::ssa::{
		Block, CoherentBody, LinearType, PhaseTerm, RepeatCount, Routine, RoutineAngle,
		RoutineKind, RoutineProgram, Terminator, Type,
	};
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 1, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	let memory = values.allocate(Type::Memory)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let token = values.allocate_linear(LinearType::Order)?;
	let binding = program.block_id(0);
	program.blocks.push(Block {
		id: binding,
		region: program.entry,
		arguments: vec![memory.clone()],
		linear_arguments: vec![token.clone()],
		instructions: vec![],
		terminator: Some(Terminator::Return {
			value: None,
			memory: memory.id,
		}),
		linear_outputs: vec![token.id],
		predecessors: vec![],
		sealed: true,
	});
	program.routines.push(Routine {
		id: program.entry,
		name: "phase".into(),
		parameters: vec![],
		kind: RoutineKind::Unitary,
		result: Type::Void,
		body: RoutineBody::Coherent(CoherentBody {
			bindings: Some(binding),
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			phase: vec![PhaseTerm {
				before_instruction: 0,
				angle: RoutineAngle::Bound {
					radians: 0.5,
					target: None,
				},
				adjoint: false,
				repeat: RepeatCount::ONE,
				span: None,
			}],
			..Default::default()
		}),
	});
	let owner = program.verify(limits)?;
	let (after, report) = super::super::optimize(&owner, StructuredQuantumOptions::default())?;
	verify_eq!(after.snapshot(), owner.snapshot())?;
	verify_eq!(
		(report.before_gates, report.after_gates, report.windows),
		(0, 0, 0)
	)
}
