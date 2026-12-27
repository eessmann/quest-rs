//! Low-level routine editing produces an unverified SSA candidate.
use googletest::prelude::*;
use quest_language::{
	Angle,
	quantum::ControlState,
	semantic::CompileLimits,
	ssa::{
		CallModifiers, CoherentBody, CoherentInstruction, CoherentOperation, LinearType, PhaseTerm,
		RepeatCount, Routine, RoutineAngle, RoutineBinding, RoutineBody, RoutineKind,
		RoutineProgram, Type,
	},
};

#[gtest]
fn equally_written_definitions_keep_distinct_program_local_identities() -> Result<()> {
	let mut program = RoutineProgram::with_capacity(2, 0, 0, CompileLimits::default())?;
	let other = RoutineProgram::with_capacity(1, 0, 0, CompileLimits::default())?;
	let first = program.entry;
	let second = program.routine_id(1);
	for id in [first, second] {
		program.routines.push(Routine {
			id,
			name: String::new(),
			parameters: vec![],
			result: Type::Void,
			kind: RoutineKind::Unitary,
			body: RoutineBody::Coherent(CoherentBody::default()),
		});
	}
	expect_ne!(first, second);
	expect_ne!(first, other.entry);
	expect_that!(program.routine(other.entry), none());
	expect_that!(program.routine(program.routine_id(2)), none());
	program.routines.last_mut().or_fail()?.name = "edited".into();
	expect_eq!(program.routine(first).or_fail()?.name, "");
	expect_eq!(program.routine(second).or_fail()?.name, "edited");
	Ok(())
}

#[gtest]
fn repeating_a_controlled_phase_preserves_the_shared_definition_and_storage_cost() -> Result<()> {
	let mut program = RoutineProgram::with_capacity(2, 0, 1, CompileLimits::default())?;
	let caller = program.entry;
	let child = program.routine_id(1);
	let control = program.slot_id(0);
	program.slots.push(quest_language::ssa::Slot {
		id: control,
		region: caller,
		name: "control".into(),
		ty: Type::Qubit(1),
		mutable: true,
		interface: quest_language::ssa::Interface::Parameter,
		reference: true,
	});
	let limits = CompileLimits::default();
	let mut values = program.value_allocator(limits)?;
	let input = values.allocate_linear(LinearType::Qubit)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let middle = values.allocate_linear(LinearType::Qubit)?;
	let output = values.allocate_linear(LinearType::Qubit)?;
	let child_order = values.allocate_linear(LinearType::Order)?;
	let call = |state, adjoint, operand, result| CoherentInstruction {
		linear_operands: vec![operand],
		linear_results: vec![result],
		operation: CoherentOperation::Call(RoutineBinding {
			routine: child,
			wires: vec![],
			angles: vec![],
		}),
		modifiers: CallModifiers {
			controls: vec![state],
			adjoint,
			repeat: RepeatCount::ONE,
		},
		span: None,
	};
	let parent = |repeat| {
		let mut negative = call(ControlState::Zero, true, middle.id, output.clone());
		negative.modifiers.repeat = repeat;
		Routine {
			id: caller,
			name: "parent".into(),
			parameters: vec![control],
			result: Type::Void,
			kind: RoutineKind::Unitary,
			body: RoutineBody::Coherent(CoherentBody {
				linear_arguments: vec![input.clone(), order.clone()],
				instructions: vec![
					call(ControlState::One, false, input.id, middle.clone()),
					negative,
				],
				linear_outputs: vec![output.id, order.id],
				..CoherentBody::default()
			}),
		}
	};
	program.routines.push(parent(RepeatCount::ONE));
	let phase = |angle| PhaseTerm {
		before_instruction: 0,
		angle: RoutineAngle::Expression(angle),
		adjoint: false,
		repeat: RepeatCount::ONE,
		span: None,
	};
	program.routines.push(Routine {
		id: child,
		name: "phase".into(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(CoherentBody {
			linear_arguments: vec![child_order.clone()],
			linear_outputs: vec![child_order.id],
			phase: vec![phase(Angle::pi(1, 4)?), phase(Angle::radians(-0.0)?)],
			..CoherentBody::default()
		}),
	});
	let fresh = program
		.value_allocator(limits)?
		.allocate_linear(LinearType::Qubit)?;
	expect_gt!(fresh.id.index(), child_order.id.index());
	let once = program.retained_bytes()?;
	let million = RepeatCount::ONE.checked_mul(1_000)?.checked_mul(1_000)?;
	expect_eq!(million.get(), 1_000_000);
	*program.routines.first_mut().or_fail()? = parent(million);
	expect_eq!(program.retained_bytes()?, once);
	expect_eq!(million.checked_mul(0)?.get(), 0);
	expect_that!(million.checked_mul(usize::MAX), err(anything()));
	Ok(())
}

#[gtest]
fn editing_a_call_keeps_control_positions_and_the_order_dependency() -> Result<()> {
	use quest_language::ssa::{
		Block, CallArgument, Instruction, InstructionKind, Order, Terminator,
	};
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(2, 1, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	let entry = program.block_id(0);
	let memory = values.allocate(Type::Memory)?;
	let operand = values.allocate_linear(LinearType::Qubit)?;
	let control = values.allocate_linear(LinearType::Qubit)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let result = values.allocate_linear(LinearType::Qubit)?;
	let updated = values.allocate_linear(LinearType::Qubit)?;
	let after = values.allocate_linear(LinearType::Order)?;
	let call = Instruction {
		kind: InstructionKind::Call {
			region: program.routine_id(1),
			arguments: vec![CallArgument::Quantum],
			modifiers: CallModifiers {
				controls: vec![ControlState::Zero],
				..CallModifiers::default()
			},
			memory: None,
		},
		results: vec![],
		linear_operands: vec![operand.id, control.id],
		linear_results: vec![result.clone(), updated.clone()],
		order: Some(Order {
			input: order.id,
			output: after.id,
		}),
		span: None,
	};
	let incoming = [operand.id, control.id, order.id];
	let outgoing = [result.id, updated.id, after.id];
	expect_eq!(
		call.call_operands(),
		Some(([operand.id].as_slice(), [control.id].as_slice()))
	);
	expect_eq!(call.linear_uses().collect::<Vec<_>>(), incoming);
	expect_eq!(call.linear_definitions().collect::<Vec<_>>(), outgoing);
	program.blocks.push(Block {
		id: entry,
		region: program.entry,
		arguments: vec![memory.clone()],
		linear_arguments: vec![operand, control, order],
		instructions: vec![call],
		terminator: Some(Terminator::End { memory: memory.id }),
		linear_outputs: outgoing.to_vec(),
		predecessors: vec![],
		sealed: true,
	});
	let fresh = program
		.value_allocator(limits)?
		.allocate_linear(LinearType::Qubit)?;
	expect_that!(outgoing.contains(&fresh.id), eq(false));
	Ok(())
}

#[gtest]
fn structural_calls_expose_each_binding_once_even_for_the_same_child() -> Result<()> {
	let program = RoutineProgram::with_capacity(3, 0, 0, CompileLimits::default())?;
	let bind = |index, wire| RoutineBinding {
		routine: program.routine_id(index),
		wires: vec![wire],
		angles: vec![],
	};
	let conjugation = CoherentOperation::Conjugation {
		outside: bind(1, 0),
		middle: bind(2, 1),
	};
	let select = CoherentOperation::Select {
		selector: 2,
		zero: bind(1, 0),
		one: bind(1, 1),
	};
	let ids = [conjugation, select]
		.iter()
		.flat_map(CoherentOperation::bindings)
		.map(|binding| (binding.routine.index(), binding.wires.clone()))
		.collect::<Vec<_>>();
	expect_eq!(
		ids,
		vec![(1, vec![0]), (2, vec![1]), (1, vec![0]), (1, vec![1])]
	);
	Ok(())
}

#[gtest]
fn cancelled_angle_terms_still_require_the_original_programs_parameter() -> Result<()> {
	use std::collections::BTreeMap;
	let program = RoutineProgram::with_capacity(1, 0, 1, CompileLimits::default())?;
	let other = RoutineProgram::with_capacity(1, 0, 1, CompileLimits::default())?;
	let formal = program.angle_parameter(program.slot_id(0))?;
	let foreign = other.angle_parameter(other.slot_id(0))?;
	expect_that!(program.angle_parameter(other.slot_id(0)), err(anything()));
	let leaf = Angle::parameter(formal)?;
	let cancelled = leaf.added(&leaf.negated()?)?;
	expect_eq!(cancelled.parameters()?, vec![formal]);
	expect_that!(
		cancelled.evaluate(&BTreeMap::from([(foreign, 1.0)])),
		err(anything())
	);
	expect_eq!(
		cancelled
			.evaluate(&BTreeMap::from([(formal, 1.0)]))?
			.to_bits(),
		0
	);
	Ok(())
}

#[gtest]
fn candidate_storage_counts_gate_bindings_during_an_edit() -> Result<()> {
	use quest_language::{
		GateKind,
		classical::{FloatWidth, ScalarType},
		matrix::UnitaryAdmission,
	};
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 1, 0, limits)?;
	let table = program.retained_bytes()?;
	let reserve = |storage_bytes| {
		RoutineProgram::with_capacity(
			1,
			1,
			0,
			CompileLimits {
				storage_bytes,
				..limits
			},
		)
	};
	reserve(table)?;
	expect_that!(reserve(table.checked_sub(1).or_fail()?), err(anything()));
	expect_that!(
		RoutineProgram::with_capacity(usize::MAX, 0, 0, limits),
		err(anything())
	);
	let mut values = program.value_allocator(limits)?;
	let angle = values.allocate(Type::Scalar(ScalarType::Float(FloatWidth::F64)))?;
	let instruction = |operation| CoherentInstruction {
		operation,
		modifiers: CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	};
	let mut body = CoherentBody {
		bindings: Some(program.block_id(0)),
		instructions: vec![
			instruction(CoherentOperation::Gate {
				gate: GateKind::U,
				angles: vec![
					RoutineAngle::Value(angle.id),
					RoutineAngle::Bound {
						radians: -0.0,
						target: None,
					},
					RoutineAngle::Expression(Angle::pi(1, 4)?),
				],
			}),
			instruction(CoherentOperation::Matrix {
				capture: 0,
				admission: UnitaryAdmission {
					residual: 0.0,
					tolerance: 1e-8,
				},
			}),
			instruction(CoherentOperation::Fence),
		],
		..CoherentBody::default()
	};
	let row = |body| Routine {
		id: program.entry,
		name: String::new(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Numerical,
		body: RoutineBody::Coherent(body),
	};
	program.routines.push(row(body.clone()));
	let gate_bytes = program.retained_bytes()?;
	body.instructions.first_mut().or_fail()?.operation = CoherentOperation::Fence;
	*program.routines.first_mut().or_fail()? = row(body);
	expect_gt!(gate_bytes, program.retained_bytes()?);
	Ok(())
}

#[gtest]
fn adjoint_can_visit_each_phase_term_in_reverse_source_order_at_a_gate_boundary() -> Result<()> {
	let angle = Angle::pi(1, 8)?;
	let term = |before_instruction, repeat| PhaseTerm {
		before_instruction,
		angle: RoutineAngle::Expression(angle.clone()),
		adjoint: false,
		repeat,
		span: None,
	};
	let mut body = CoherentBody::default();
	body.instructions.push(CoherentInstruction {
		operation: CoherentOperation::Fence,
		modifiers: CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	});
	body.phase = vec![
		term(0, RepeatCount::ONE),
		term(1, RepeatCount::ONE.checked_mul(3)?),
		term(1, RepeatCount::ONE.checked_mul(5)?),
	];
	let reversed = body
		.phase_before(1)
		.iter()
		.rev()
		.map(|t| t.repeat.get())
		.collect::<Vec<_>>();
	expect_eq!(reversed, vec![5, 3]);
	expect_that!(body.phase_before(0), len(eq(1)));
	Ok(())
}
