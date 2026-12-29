//! Exercise the verifier at the same candidate boundary for every edit.
use super::{coherent_root, mixed_calls, with_bindings};
use crate::{
	Angle, BoundAngleTarget as Target, GateKind, ParameterId,
	classical::ScalarType,
	matrix::UnitaryAdmission,
	quantum::ControlState,
	semantic::{CompileLimits, SemanticError},
	ssa::{
		CallModifiers, CoherentBody, CoherentInstruction, CoherentOperation as Op, LinearId,
		LinearType, PhaseTerm, RepeatCount, Routine, RoutineAngle, RoutineBinding, RoutineBody,
		RoutineId, RoutineKind, RoutineProgram, Type,
	},
};
use googletest::prelude::*;

fn check(
	program: &RoutineProgram,
	limits: CompileLimits,
) -> std::result::Result<(), SemanticError> {
	program.clone().verify(limits)?;
	Ok(())
}

fn root(program: &mut RoutineProgram) -> Result<&mut CoherentBody> {
	let RoutineBody::Coherent(body) = &mut program.routines.first_mut().or_fail()?.body else {
		return Err(std::io::Error::other("expected coherent root").into());
	};
	Ok(body)
}

#[gtest]
fn inline_definitions_share_the_callers_and_bindings_linear_namespace() -> Result<()> {
	for mut program in [mixed_calls()?, with_bindings()?] {
		check(&program, CompileLimits::default())?;
		let duplicate = program
			.blocks
			.first()
			.or_fail()?
			.linear_arguments
			.last()
			.or_fail()?
			.id;
		let body = root(&mut program)?;
		body.linear_arguments.last_mut().or_fail()?.id = duplicate;
		*body.linear_outputs.last_mut().or_fail()? = duplicate;
		verify_true!(check(&program, CompileLimits::default()).is_err())?;
	}
	Ok(())
}

fn operation_program(
	wires: usize,
	operation: Op,
	modifiers: CallModifiers,
) -> Result<RoutineProgram> {
	let mut program = coherent_root()?;
	let mut values = program.value_allocator(CompileLimits::default())?;
	for position in 1..wires {
		let mut slot = program.slots.last().or_fail()?.clone();
		slot.id = program.slot_id(program.slots.len());
		slot.name = format!("q{position}");
		program
			.routines
			.first_mut()
			.or_fail()?
			.parameters
			.push(slot.id);
		program.slots.push(slot);
	}
	let body = root(&mut program)?;
	let order = body.linear_arguments.pop().or_fail()?;
	for _ in 1..wires {
		body.linear_arguments
			.push(values.allocate_linear(LinearType::Qubit)?);
	}
	let linear_results = (0..wires)
		.map(|_| values.allocate_linear(LinearType::Qubit))
		.collect::<std::result::Result<Vec<_>, _>>()?;
	body.linear_outputs = linear_results
		.iter()
		.map(|wire| wire.id)
		.chain([order.id])
		.collect();
	body.instructions.push(CoherentInstruction {
		operation,
		modifiers,
		linear_operands: body.linear_arguments.iter().map(|wire| wire.id).collect(),
		linear_results,
		span: None,
	});
	body.linear_arguments.push(order);
	Ok(program)
}

fn instruction(program: &mut RoutineProgram) -> Result<&mut CoherentInstruction> {
	root(program)?.instructions.first_mut().or_fail()
}

#[gtest]
fn each_instruction_consumes_distinct_live_qubits_and_returns_each_to_its_position() -> Result<()> {
	let limits = CompileLimits::default();
	let mut original = operation_program(
		2,
		Op::Gate {
			gate: GateKind::Cx,
			angles: vec![],
		},
		CallModifiers::default(),
	)?;
	let sparse = LinearId::new(original.id, usize::MAX);
	instruction(&mut original)?
		.linear_results
		.first_mut()
		.or_fail()?
		.id = sparse;
	*root(&mut original)?.linear_outputs.first_mut().or_fail()? = sparse;
	check(&original, limits)?;

	let mut broken = original.clone();
	let body = root(&mut broken)?;
	let [a, b, _] = body.linear_outputs.as_mut_slice() else {
		return fail!("missing outputs");
	};
	std::mem::swap(a, b);
	verify_true!(check(&broken, limits).is_err())?;

	let mut broken = original.clone();
	instruction(&mut broken)?
		.linear_results
		.first_mut()
		.or_fail()?
		.ty = LinearType::Order;
	verify_true!(check(&broken, limits).is_err())?;
	let mut broken = original.clone();
	instruction(&mut broken)?.linear_results.pop();
	verify_true!(check(&broken, limits).is_err())?;
	let first = *instruction(&mut original)?
		.linear_operands
		.first()
		.or_fail()?;
	let order = root(&mut original)?.linear_arguments.last().or_fail()?.id;
	for invalid in [
		first,
		sparse,
		order,
		LinearId::new(coherent_root()?.id, first.index()),
	] {
		let mut broken = original.clone();
		*instruction(&mut broken)?
			.linear_operands
			.last_mut()
			.or_fail()? = invalid;
		verify_true!(check(&broken, limits).is_err())?;
	}
	Ok(())
}

fn zero_power() -> Result<CallModifiers> {
	Ok(CallModifiers {
		controls: vec![ControlState::Zero],
		adjoint: true,
		repeat: RepeatCount::ONE.checked_mul(0)?,
	})
}

fn opaque(radians: f64) -> RoutineAngle {
	RoutineAngle::Bound {
		radians,
		target: None,
	}
}

#[gtest]
fn control_suffix_is_distinct_from_gate_operands_even_at_zero_power() -> Result<()> {
	let limits = CompileLimits::default();
	let phase = Op::Gate {
		gate: GateKind::GlobalPhase,
		angles: vec![opaque(-0.0)],
	};
	let cx = Op::Gate {
		gate: GateKind::Cx,
		angles: vec![],
	};
	check(&operation_program(3, cx.clone(), zero_power()?)?, limits)?;
	check(&operation_program(1, phase.clone(), zero_power()?)?, limits)?;
	check(
		&operation_program(2, Op::Fence, CallModifiers::default())?,
		limits,
	)?;
	let mut unconditional = operation_program(1, phase.clone(), CallModifiers::default())?;
	let body = root(&mut unconditional)?;
	let item = body.instructions.first_mut().or_fail()?;
	*body.linear_outputs.first_mut().or_fail()? = item.linear_operands.pop().or_fail()?;
	item.linear_results.clear();
	verify_true!(check(&unconditional, limits).is_err())?;
	for program in [
		operation_program(2, cx, zero_power()?)?,
		operation_program(2, Op::Fence, zero_power()?)?,
		operation_program(
			1,
			Op::Gate {
				gate: GateKind::Rz,
				angles: vec![],
			},
			CallModifiers::default(),
		)?,
		operation_program(
			1,
			phase,
			CallModifiers {
				controls: vec![ControlState::One, ControlState::Zero],
				..zero_power()?
			},
		)?,
	] {
		verify_true!(check(&program, limits).is_err())?;
	}
	Ok(())
}

fn add_child(program: &mut RoutineProgram, kind: RoutineKind, width: usize) -> Result<RoutineId> {
	let id = program.routine_id(program.routines.len());
	let mut values = program.value_allocator(CompileLimits::default())?;
	let mut parameters = Vec::new();
	let mut arguments = Vec::new();
	for position in 0..=width {
		let mut slot = program
			.slots
			.get(usize::from(position != 0))
			.or_fail()?
			.clone();
		slot.id = program.slot_id(program.slots.len());
		slot.region = id;
		slot.name = format!("p{position}");
		parameters.push(slot.id);
		program.slots.push(slot);
		if position != 0 {
			arguments.push(values.allocate_linear(LinearType::Qubit)?);
		}
	}
	arguments.push(values.allocate_linear(LinearType::Order)?);
	program.routines.push(Routine {
		id,
		parameters,
		kind,
		name: format!("child{}", id.index()),
		result: Type::Void,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: arguments.iter().map(|arg| arg.id).collect(),
			linear_arguments: arguments,
			..CoherentBody::default()
		}),
	});
	Ok(id)
}

fn bind(routine: RoutineId, wires: &[usize]) -> RoutineBinding {
	RoutineBinding {
		routine,
		wires: wires.to_vec(),
		angles: vec![opaque(0.25)],
	}
}

#[gtest]
fn only_weaker_kinds_can_be_claimed_even_for_unexecuted_operations() -> Result<()> {
	use RoutineKind::{Effectful, Numerical, Unitary};
	let limits = CompileLimits::default();
	let mut program = operation_program(
		2,
		Op::Matrix {
			capture: 0,
			admission: UnitaryAdmission {
				residual: 0.,
				tolerance: 1e-10,
			},
		},
		zero_power()?,
	)?;
	let matrix = crate::NumericalOperator::from_fn(2, crate::MatrixPolicy::default(), |r, c| {
		f64::from(r == c).into()
	})?;
	let payload = crate::QuantumPayload::Matrix {
		matrix,
		control_states: std::sync::Arc::default(),
	};
	let captures = crate::ssa::Captures {
		quantum: std::sync::Arc::new([(0, payload)].into()),
		..crate::ssa::Captures::default()
	};
	verify_true!(
		program
			.clone()
			.verify_with_captures(captures.clone(), limits)
			.is_err()
	)?;
	program.routines.first_mut().or_fail()?.kind = Numerical;
	program.clone().verify_with_captures(captures, limits)?;
	let child = add_child(&mut program, Numerical, 1)?;
	instruction(&mut program)?.operation = Op::Call(bind(child, &[0]));
	check(&program, limits)?;
	program.routines.first_mut().or_fail()?.kind = Unitary;
	verify_true!(check(&program, limits).is_err())?;
	program.routines.first_mut().or_fail()?.kind = Effectful;
	check(&program, limits)?;
	program.routines.last_mut().or_fail()?.kind = Effectful;
	verify_true!(check(&program, limits).is_err())?;

	let mut cfg = mixed_calls()?;
	cfg.routines.get_mut(1).or_fail()?.kind = Numerical;
	verify_true!(check(&cfg, limits).is_err())?;
	let mut formal = coherent_root()?;
	formal.slots.first_mut().or_fail()?.ty = Type::Scalar(ScalarType::Bool);
	verify_true!(check(&formal, limits).is_err())
}

#[gtest]
fn direct_and_structured_calls_project_exactly_the_declared_qubits_and_angles() -> Result<()> {
	use RoutineKind::{Numerical, Unitary};
	let limits = CompileLimits::default();
	let mut program = operation_program(3, Op::Fence, zero_power()?)?;
	let left = add_child(&mut program, Unitary, 1)?;
	let right = add_child(&mut program, Numerical, 1)?;
	let pair = add_child(&mut program, Unitary, 2)?;
	program.routines.first_mut().or_fail()?.kind = Numerical;
	let select = |selector, zero, one| Op::Select {
		selector,
		zero,
		one,
	};
	let conjugation = |outside, middle| Op::Conjugation { outside, middle };
	for good in [
		Op::Call(bind(pair, &[1, 0])),
		conjugation(bind(pair, &[0, 1]), bind(right, &[0])),
		conjugation(bind(left, &[0]), bind(right, &[1])),
		select(1, bind(left, &[0]), bind(right, &[0])),
	] {
		instruction(&mut program)?.operation = good;
		check(&program, limits)?;
	}
	let mut no_angles = bind(pair, &[1, 0]);
	no_angles.angles.clear();
	for bad in [
		Op::Call(bind(pair, &[1, 1])),
		Op::Call(bind(pair, &[1, 2])),
		Op::Call(bind(pair, &[0, usize::MAX])),
		Op::Call(bind(pair, &[0])),
		Op::Call(bind(left, &[0])),
		Op::Call(no_angles),
		Op::Call(bind(coherent_root()?.entry, &[0, 1])),
		Op::Call(bind(program.routine_id(usize::MAX), &[0, 1])),
		conjugation(bind(right, &[0]), bind(left, &[1])),
		conjugation(bind(left, &[1]), bind(right, &[1])),
		conjugation(bind(pair, &[0, 0]), bind(right, &[1])),
		select(0, bind(left, &[0]), bind(right, &[1])),
		select(0, bind(left, &[1]), bind(right, &[0])),
		select(usize::MAX, bind(left, &[0]), bind(right, &[1])),
		select(1, bind(left, &[0]), bind(coherent_root()?.entry, &[0])),
	] {
		instruction(&mut program)?.operation = bad;
		verify_true!(check(&program, limits).is_err())?;
	}
	instruction(&mut program)?.modifiers.controls.clear();
	instruction(&mut program)?.operation = select(0, bind(left, &[1]), bind(right, &[2]));
	check(&program, limits)?;
	instruction(&mut program)?.operation = select(0, bind(pair, &[1, 2]), bind(right, &[2]));
	verify_true!(check(&program, limits).is_err())?;
	instruction(&mut program)?.operation = select(0, bind(left, &[1]), bind(right, &[2]));
	program
		.routines
		.get_mut(right.index())
		.or_fail()?
		.parameters
		.reverse();
	verify_true!(check(&program, limits).is_err())
}

#[gtest]
fn phase_terms_keep_source_order_and_belong_to_their_own_binding_block() -> Result<()> {
	let limits = CompileLimits::default();
	let mut program = with_bindings()?;
	let body = root(&mut program)?;
	let mut last = body.phase.first().or_fail()?.clone();
	last.before_instruction = 1;
	last.repeat = RepeatCount::ONE.checked_mul(0)?;
	body.phase.extend([last.clone(), last.clone()]);
	body.instructions.push(CoherentInstruction {
		operation: Op::Fence,
		modifiers: CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	});
	check(&program, limits)?;
	for position in [0, 2, usize::MAX] {
		let mut edit = program.clone();
		root(&mut edit)?
			.phase
			.last_mut()
			.or_fail()?
			.before_instruction = position;
		verify_true!(check(&edit, limits).is_err())?;
	}
	let memory = program
		.blocks
		.first()
		.or_fail()?
		.arguments
		.first()
		.or_fail()?
		.id;
	let foreign = root(&mut with_bindings()?)?
		.phase
		.first()
		.or_fail()?
		.angle
		.clone();
	for angle in [RoutineAngle::Value(memory), foreign] {
		let mut edit = program.clone();
		root(&mut edit)?.phase.last_mut().or_fail()?.angle = angle;
		verify_true!(check(&edit, limits).is_err())?;
	}

	add_child(&mut program, RoutineKind::Unitary, 1)?;
	let RoutineBody::Coherent(child) = &mut program.routines.last_mut().or_fail()?.body else {
		return fail!("missing child");
	};
	last.before_instruction = 0;
	child.phase.push(last);
	verify_true!(check(&program, limits).is_err())
}

fn cancelled(id: ParameterId) -> Result<RoutineAngle> {
	let source = Angle::parameter(id)?;
	Ok(RoutineAngle::Expression(source.added(&source.negated()?)?))
}

#[gtest]
fn cancelled_leaves_still_name_local_scalar_formals_at_every_use() -> Result<()> {
	let limits = CompileLimits::default();
	let mut program = operation_program(2, Op::Fence, zero_power()?)?;
	let child = add_child(&mut program, RoutineKind::Unitary, 1)?;
	let local = program.angle_parameter(program.slot_id(0))?;
	let foreign = coherent_root()?;
	let gate = |angle| Op::Gate {
		gate: GateKind::Rx,
		angles: vec![angle],
	};
	instruction(&mut program)?.operation = gate(cancelled(local)?);
	root(&mut program)?.phase.push(PhaseTerm {
		angle: cancelled(local)?,
		before_instruction: 0,
		repeat: RepeatCount::ONE.checked_mul(0)?,
		adjoint: true,
		span: None,
	});
	check(&program, limits)?;
	for id in [
		foreign.angle_parameter(foreign.slot_id(0))?,
		program.angle_parameter(program.slot_id(1))?,
		program.angle_parameter(program.slot_id(3))?,
		program.angle_parameter(program.slot_id(usize::MAX))?,
	] {
		let mut edit = program.clone();
		instruction(&mut edit)?.operation = gate(cancelled(id)?);
		verify_true!(check(&edit, limits).is_err())?;
		let mut edit = program.clone();
		root(&mut edit)?.phase.first_mut().or_fail()?.angle = cancelled(id)?;
		verify_true!(check(&edit, limits).is_err())?;
		let mut edit = program.clone();
		let mut binding = bind(child, &[0]);
		binding.angles = vec![cancelled(id)?];
		instruction(&mut edit)?.operation = Op::Call(binding);
		verify_true!(check(&edit, limits).is_err())?;
	}
	Ok(())
}

#[gtest]
fn bound_evidence_must_round_to_the_executed_bits_including_opaque_signed_zero() -> Result<()> {
	let limits = CompileLimits::default();
	let gate = |angle| Op::Gate {
		gate: GateKind::Rz,
		angles: vec![angle],
	};
	let bound = |radians, target| RoutineAngle::Bound {
		radians,
		target: Some(target),
	};
	let pi = |denominator: i32| Target::RationalPi {
		numerator: 1.into(),
		denominator: denominator.into(),
	};
	let affine = Target::AffinePi {
		radians_numerator: 1.into(),
		radians_denominator: 2.into(),
		pi_numerator: 1.into(),
		pi_denominator: 4.into(),
	};
	let negative_zero = Target::DyadicRadians {
		bits: (-0.0f64).to_bits(),
	};
	for good in [
		opaque(-0.0),
		bound(-0.0, negative_zero.clone()),
		bound(std::f64::consts::FRAC_PI_2, pi(2)),
		bound(1.285_398_163_397_448_3, affine.clone()),
	] {
		check(&operation_program(2, gate(good), zero_power()?)?, limits)?;
	}
	for bad in [
		opaque(f64::NAN),
		opaque(f64::INFINITY),
		bound(0.0, negative_zero),
		bound(0.0, pi(0)),
		bound(std::f64::consts::FRAC_PI_2.next_up(), pi(2)),
		bound(1.285_398_163_397_448_5, affine),
		bound(
			0.0,
			Target::AffinePi {
				radians_numerator: 1.into(),
				radians_denominator: 0.into(),
				pi_numerator: 1.into(),
				pi_denominator: 4.into(),
			},
		),
		bound(
			0.0,
			Target::RationalPi {
				numerator: 1.into(),
				denominator: std::ops::Shl::shl(dashu_int::IBig::from(1), 16_384usize),
			},
		),
	] {
		let program = operation_program(2, gate(bad), zero_power()?)?;
		verify_true!(check(&program, limits).is_err())?;
	}
	Ok(())
}

#[gtest]
fn exact_compile_limits_cover_binding_work_and_scratch_once_for_a_million_repeats() -> Result<()> {
	use crate::{SourceId, SourceSpan, diagnostic::ResourceKind};
	let mut program = operation_program(2, Op::Fence, zero_power()?)?;
	let child = add_child(&mut program, RoutineKind::Unitary, 1)?;
	let mut binding = bind(child, &[0]);
	binding.angles = vec![RoutineAngle::Bound {
		radians: std::f64::consts::FRAC_PI_2,
		target: Some(Target::RationalPi {
			numerator: 1.into(),
			denominator: 2.into(),
		}),
	}];
	let span = Some(SourceSpan::location(SourceId::new(1), 5..12)?);
	let call = instruction(&mut program)?;
	call.operation = Op::Call(binding);
	call.span = span;
	call.modifiers.repeat = RepeatCount::ONE;
	let mut limits = CompileLimits {
		// Two definitions, one instruction and seven linear values.
		// One child reference, two actuals and two one-limb coefficients.
		nodes: 15,
		..CompileLimits::default()
	};
	check(&program, limits)?;
	let mut low = program.retained_bytes()?;
	let mut high = limits.storage_bytes;
	while low < high {
		let middle = low.midpoint(high);
		if check(
			&program,
			CompileLimits {
				storage_bytes: middle,
				..limits
			},
		)
		.is_ok()
		{
			high = middle;
		} else {
			low = middle.checked_add(1).or_fail()?;
		}
	}
	limits.storage_bytes = high;
	for count in [1, 0, 1_000_000] {
		instruction(&mut program)?.modifiers.repeat = RepeatCount::ONE.checked_mul(count)?;
		check(&program, limits)?;
		for (short, kind) in [
			(
				CompileLimits {
					nodes: 14,
					..limits
				},
				ResourceKind::CompileNodes,
			),
			(
				CompileLimits {
					storage_bytes: high.checked_sub(1).or_fail()?,
					..limits
				},
				ResourceKind::StorageBytes,
			),
		] {
			let error = check(&program, short).err().or_fail()?;
			verify_eq!(error.resource.or_fail()?.resource, kind)?;
			verify_eq!(error.span, span)?;
		}
	}
	Ok(())
}

#[gtest]
fn an_adjoint_of_exact_zero_preserves_both_its_evidence_and_executed_sign() -> Result<()> {
	use crate::rational::RBig;
	use std::collections::BTreeMap;
	let limits = CompileLimits::default();
	let rotation = |target| {
		operation_program(
			1,
			Op::Gate {
				gate: GateKind::Ry,
				angles: vec![RoutineAngle::Bound {
					radians: -0.0,
					target: Some(target),
				}],
			},
			CallModifiers::default(),
		)
	};
	let empty = BTreeMap::new();
	for source in [Angle::pi(0, 1)?, Angle::affine(RBig::ZERO, RBig::ZERO)?] {
		source.evaluate(&empty)?;
		let (radians, target) = source.negated()?.evaluate_target(&empty)?;
		verify_eq!(radians.to_bits(), (-0.0_f64).to_bits())?;
		check(&rotation(target)?, limits)?;
	}
	// A strictly positive value rounded down to zero still has a sign.
	let positive = Target::RationalPi {
		numerator: 1.into(),
		denominator: std::ops::Shl::shl(dashu_int::IBig::from(1), 1200usize),
	};
	verify_true!(check(&rotation(positive)?, limits).is_err())
}

#[gtest]
fn a_source_in_the_second_select_arm_needs_storage_before_any_angle_traversal() -> Result<()> {
	use crate::{SourceId, SourceSpan, diagnostic::ResourceKind};
	let mut program = operation_program(3, Op::Fence, zero_power()?)?;
	let child = add_child(&mut program, RoutineKind::Unitary, 1)?;
	let mut one = bind(child, &[0]);
	one.angles = vec![cancelled(program.angle_parameter(program.slot_id(0))?)?];
	let span = Some(SourceSpan::location(SourceId::new(1), 7..13)?);
	let select = instruction(&mut program)?;
	select.operation = Op::Select {
		selector: 1,
		zero: bind(child, &[0]),
		one,
	};
	select.span = span;
	let limits = CompileLimits::default();
	check(&program, limits)?;
	let error = check(
		&program,
		CompileLimits {
			storage_bytes: 0,
			..limits
		},
	)
	.err()
	.or_fail()?;
	verify_eq!(
		error.resource.or_fail()?.resource,
		ResourceKind::StorageBytes
	)?;
	verify_eq!(error.span, span)
}

#[gtest]
fn caller_order_includes_a_nested_binding_even_at_zero_repeats() -> Result<()> {
	use crate::ssa::{InstructionKind, Order};
	let limits = CompileLimits::default();
	let mut program = mixed_calls()?;
	let child = add_child(&mut program, RoutineKind::Unitary, 0)?;
	let theta = Angle::parameter(
		program.angle_parameter(
			program
				.routines
				.last()
				.or_fail()?
				.parameters
				.first()
				.copied()
				.or_fail()?,
		)?,
	)?;
	let RoutineBody::Coherent(leaf) = &mut program.routines.last_mut().or_fail()?.body else {
		return fail!("expected child");
	};
	leaf.phase.push(PhaseTerm {
		before_instruction: 0,
		angle: RoutineAngle::Expression(theta.added(&theta)?),
		adjoint: false,
		repeat: RepeatCount::ONE,
		span: None,
	});
	root(&mut program)?.instructions.push(CoherentInstruction {
		operation: Op::Call(bind(child, &[])),
		modifiers: CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	});
	let mut values = program.value_allocator(limits)?;
	let block = program.blocks.first_mut().or_fail()?;
	let site = block.instructions.get_mut(1).or_fail()?;
	let InstructionKind::Call { modifiers, .. } = &mut site.kind else {
		return fail!("expected call");
	};
	modifiers.repeat = crate::ssa::Repetition::Fixed(RepeatCount::ONE.checked_mul(0)?);
	verify_true!(program.clone().verify(limits).is_err())?;
	let block = program.blocks.first_mut().or_fail()?;
	let input = block.linear_arguments.last().or_fail()?.id;
	let output = values.allocate_linear(LinearType::Order)?.id;
	block.instructions.get_mut(1).or_fail()?.order = Some(Order { input, output });
	block
		.instructions
		.last_mut()
		.or_fail()?
		.order
		.as_mut()
		.or_fail()?
		.input = output;
	program.clone().verify(limits)?;
	let RoutineBody::Coherent(leaf) = &mut program.routines.last_mut().or_fail()?.body else {
		return fail!("expected child");
	};
	leaf.phase.clear();
	verify_true!(program.verify(limits).is_err())
}

#[gtest]
fn a_closed_phase_must_have_finite_source_values_even_at_zero_power() -> Result<()> {
	let mut program = coherent_root()?;
	let huge = Angle::rational_pi(crate::rational::RBig::from(std::ops::Shl::shl(
		dashu_int::IBig::from(1),
		1100usize,
	)))?;
	root(&mut program)?.phase.push(PhaseTerm {
		before_instruction: 0,
		angle: RoutineAngle::Expression(huge.added(&huge.negated()?)?),
		adjoint: false,
		repeat: RepeatCount::ONE.checked_mul(0)?,
		span: None,
	});
	verify_true!(program.verify(CompileLimits::default()).is_err())
}
