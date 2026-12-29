//! Low-level, independently verified calls at the admission and replay boundary.
use super::{Bindings, Invocation, Progress};
use crate::{
	Angle,
	classical::{FloatWidth, ScalarType},
	semantic::CompileLimits,
	ssa::{
		CallModifiers, CoherentBody, CoherentInstruction, CoherentOperation as Op, Interface,
		LinearType, PhaseTerm, RepeatCount, Repetition, Routine, RoutineAngle, RoutineBinding,
		RoutineBody, RoutineKind, RoutineProgram, Slot, Type, VerifiedRoutineProgram,
	},
	vm::{InterpreterLimits, RuntimeCause, repetition::BoundPower},
};
use googletest::prelude::*;
use std::{io, num::NonZeroUsize};

fn phase_terms(actual: Angle) -> Result<Vec<PhaseTerm>> {
	let phase = |angle| PhaseTerm {
		before_instruction: 0,
		angle: RoutineAngle::Expression(angle),
		adjoint: false,
		repeat: RepeatCount::ONE,
		span: None,
	};

	// A cancelled intermediate can still overflow, although the final
	// affine expression remains finite for all finite parameter values.
	let large = actual.scaled_ratio(5.into(), 3.into())?;
	let cancelled = large.added(&large.negated()?)?;
	let shifted = actual
		.scaled_ratio(2.into(), 3.into())?
		.added(&Angle::pi(1, 7)?)?
		.added(&cancelled)?;
	Ok(vec![phase(actual), phase(shifted)])
}

fn operation(operation: Op) -> CoherentInstruction {
	CoherentInstruction {
		operation,
		modifiers: CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	}
}

fn components(select_count: usize) -> Result<VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(3, 0, 3, limits)?;
	let mut values = program.value_allocator(limits)?;
	let root = program.entry;
	let leaf = program.routine_id(1);
	let empty = program.routine_id(2);
	let theta = program.slot_id(0);
	let phi = program.slot_id(1);
	let selector = program.slot_id(2);
	for (id, region, name) in [
		(theta, root, "theta"),
		(phi, leaf, "phi"),
		(selector, root, "select"),
	] {
		let wire = id == selector;
		program.slots.push(Slot {
			id,
			region,
			name: name.into(),
			ty: if wire {
				Type::Qubit(1)
			} else {
				Type::Scalar(ScalarType::Float(FloatWidth::F64))
			},
			mutable: wire,
			reference: wire,
			interface: Interface::Parameter,
		});
	}
	let parameter = Angle::parameter(program.angle_parameter(theta)?)?;
	let child = |angle| RoutineBinding {
		routine: leaf,
		wires: vec![],
		angles: vec![RoutineAngle::Expression(angle)],
	};
	let mut skipped = operation(Op::Call(RoutineBinding {
		routine: empty,
		wires: vec![],
		angles: vec![],
	}));
	skipped.modifiers.repeat = RepeatCount::ONE.checked_mul(usize::MAX)?;
	let mut select = operation(Op::Select {
		selector: 0,
		zero: child(parameter.clone()),
		one: child(parameter.negated()?),
	});
	select.modifiers.repeat = RepeatCount::ONE.checked_mul(select_count)?;
	let wire = values.allocate_linear(LinearType::Qubit)?;
	let output = values.allocate_linear(LinearType::Qubit)?;
	select.linear_operands.push(wire.id);
	select.linear_results.push(output.clone());
	let conjugation = operation(Op::Conjugation {
		outside: child(parameter.clone()),
		middle: child(parameter),
	});
	let phases = phase_terms(Angle::parameter(program.angle_parameter(phi)?)?)?;
	for (id, name, parameters, mut body) in [
		(
			root,
			"root",
			vec![theta, selector],
			CoherentBody {
				linear_arguments: vec![wire],
				linear_outputs: vec![output.id],
				instructions: vec![skipped, select, conjugation],
				..CoherentBody::default()
			},
		),
		(
			leaf,
			"phases",
			vec![phi],
			CoherentBody {
				phase: phases,
				..CoherentBody::default()
			},
		),
		(
			empty,
			"empty",
			vec![],
			CoherentBody {
				instructions: vec![operation(Op::Fence)],
				..CoherentBody::default()
			},
		),
	] {
		let token = values.allocate_linear(LinearType::Order)?;
		body.linear_outputs.push(token.id);
		body.linear_arguments.push(token);
		program.routines.push(Routine {
			id,
			name: name.into(),
			parameters,
			result: Type::Void,
			kind: RoutineKind::Unitary,
			body: RoutineBody::Coherent(body),
		});
	}
	Ok(program.verify(limits)?)
}

fn invocation<'a>(
	checked: &VerifiedRoutineProgram,
	count: usize,
	angles: &'a [f64],
) -> Result<Invocation<'a>> {
	let repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(count)?);
	let power = BoundPower::bind::<io::Error>(
		&CallModifiers {
			repeat,
			..CallModifiers::default()
		},
		|_| Err(RuntimeCause::Uninitialized),
	)
	.or_fail()?;
	Ok(Invocation {
		routine: checked.program().entry,
		width: NonZeroUsize::MIN,
		angles,
		power,
	})
}
fn start() -> Progress<'static> {
	Progress {
		context: &[],
		steps: 0,
		instruction: 0,
		span: None,
		completed_measurements: 0,
		completed_resets: 0,
	}
}

#[gtest]
fn both_select_arms_bind_once_and_the_outside_of_a_conjugation_runs_twice() -> Result<()> {
	let checked = components(1)?;
	// Root and three sites, one empty frame and fence, and four visits
	// to a frame with two phases. Replay uses two arms plus V, A, V†.
	for (count, steps) in [(0, 18usize), (1, 28), (100_000, 1_000_018)] {
		let limits = InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		};
		let mut bindings = Bindings::new::<io::Error>(&checked, limits)?;
		let call = invocation(&checked, count, &[-0.0])?;
		let admitted = bindings.admit::<io::Error>(call, start())?;
		verify_eq!(admitted.steps(), steps)?;
		let (broadcast, mut replay) = admitted.into_replay();
		verify_eq!(broadcast.steps(), steps.checked_sub(18).or_fail()?)?;
		verify_false!(replay.has_work(0).or_fail()?)?;
		verify_false!(replay.child_has_work(0, 0).or_fail()?)?;
		verify_true!(replay.has_work(1).or_fail()?)?;
		for (arm, expected) in [(1, 0.0f64), (0, -0.0)] {
			replay.enter(1, arm).or_fail()?;
			verify_eq!(replay.phase(0).or_fail()?.to_bits(), expected.to_bits())?;
			replay.leave().or_fail()?;
		}
	}
	Ok(())
}

#[gtest]
fn the_same_expression_is_rebound_to_each_paths_actuals_after_an_overflow() -> Result<()> {
	use crate::classical::ValueError;
	let checked = components(1)?;
	let limits = InterpreterLimits::default();
	let bytes = Bindings::storage_bytes(&checked, limits).or_fail()?;
	let too_small = InterpreterLimits {
		storage_bytes: bytes.checked_sub(1).or_fail()?,
		..limits
	};
	let failure = Bindings::new::<io::Error>(&checked, too_small)
		.err()
		.or_fail()?;
	verify_true!(matches!(failure.cause, RuntimeCause::StorageLimit))?;
	let mut bindings = Bindings::new::<io::Error>(
		&checked,
		InterpreterLimits {
			storage_bytes: bytes,
			..limits
		},
	)?;
	let failure = bindings
		.admit::<io::Error>(invocation(&checked, 0, &[f64::MAX])?, start())
		.err()
		.or_fail()?;
	verify_true!(matches!(
		failure.cause,
		RuntimeCause::Value(ValueError::NonFinite)
	))?;
	for theta in [3.0f64, -1.5] {
		let admitted = bindings.admit::<io::Error>(invocation(&checked, 1, &[theta])?, start())?;
		let (_, mut replay) = admitted.into_replay();
		for (arm, signed) in [(1, -theta), (0, theta)] {
			let parameter = checked
				.program()
				.angle_parameter(checked.program().slot_id(1))?;
			let expression = Angle::parameter(parameter)?
				.scaled_ratio(2.into(), 3.into())?
				.added(&Angle::pi(1, 7)?)?;
			let expected_shift =
				expression.evaluate(&std::collections::BTreeMap::from([(parameter, signed)]))?;
			replay.enter(1, arm).or_fail()?;
			verify_eq!(replay.phase(0).or_fail()?.to_bits(), signed.to_bits())?;
			verify_eq!(
				replay.phase(1).or_fail()?.to_bits(),
				expected_shift.to_bits()
			)?;
			replay.leave().or_fail()?;
		}
	}
	Ok(())
}

fn captured_range() -> Result<RoutineProgram> {
	use crate::ssa::{Block, Instruction, InstructionKind as K, Order, Terminator};
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 1, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	let id = program.entry;
	let entry = program.block_id(0);
	let memory = values.allocate(Type::Memory)?;
	let integer = Type::Scalar(ScalarType::Int(crate::classical::Width::new(32)?));
	let count = values.allocate(integer.clone())?;
	let successor = values.allocate(integer.clone())?;
	let more = values.allocate(Type::Scalar(ScalarType::Bool))?;
	let radians = values.allocate(Type::Scalar(ScalarType::Float(FloatWidth::F64)))?;
	let start = values.allocate_linear(LinearType::Order)?;
	let loaded = values.allocate_linear(LinearType::Order)?;
	let advanced = values.allocate_linear(LinearType::Order)?;
	let converted = values.allocate_linear(LinearType::Order)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let instruction = |input, output, kind, results| Instruction {
		kind,
		results,
		linear_operands: vec![],
		linear_results: vec![],
		order: Some(Order { input, output }),
		span: None,
	};
	program.blocks.push(Block {
		id: entry,
		region: id,
		predecessors: vec![],
		sealed: true,
		terminator: Some(Terminator::Return {
			value: None,
			memory: memory.id,
		}),
		arguments: vec![memory],
		instructions: vec![
			instruction(
				start.id,
				loaded.id,
				K::Capture {
					index: 0,
					ty: integer,
				},
				vec![count.clone()],
			),
			instruction(
				loaded.id,
				advanced.id,
				K::RangeAdvance {
					current: count.id,
					step: count.id,
					end: count.id,
				},
				vec![successor.clone(), more],
			),
			instruction(
				advanced.id,
				converted.id,
				K::GateParameter {
					value: successor.id,
				},
				vec![radians.clone()],
			),
		],
		linear_arguments: vec![start],
		linear_outputs: vec![converted.id],
	});
	program.routines.push(Routine {
		id,
		name: "range".into(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(CoherentBody {
			bindings: Some(entry),
			phase: vec![PhaseTerm {
				before_instruction: 0,
				angle: RoutineAngle::Value(radians.id),
				adjoint: false,
				repeat: RepeatCount::ONE,
				span: None,
			}],
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			..CoherentBody::default()
		}),
	});
	Ok(program)
}

#[gtest]
fn scalar_prologue_uses_the_same_checked_bank_even_at_zero_power() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		ssa::Captures,
	};
	let candidate = captured_range()?;
	for n in [2, 0, -3] {
		let scalar = ScalarValue::signed(Width::new(32)?, n)?;
		let bank = Captures {
			scalars: [scalar].into(),
			..Captures::default()
		};
		let checked = candidate
			.clone()
			.verify_with_captures(bank, CompileLimits::default())?;
		let mut bindings = Bindings::new::<io::Error>(&checked, InterpreterLimits::default())?;
		let result =
			bindings.admit::<io::Error>(invocation(&checked, usize::from(n != 0), &[])?, start());
		if n == 0 {
			let failure = result.err().or_fail()?;
			verify_true!(
				matches!(failure.cause,RuntimeCause::Assertion(message) if message=="range step cannot be zero")
			)?;
			verify_eq!(failure.instruction, Some(1))?;
		} else {
			let admitted = result?;
			verify_eq!(admitted.steps(), 6)?;
			verify_eq!(admitted.program().captures().scalars.first(), Some(&scalar))?;
			verify_eq!(
				admitted.into_replay().1.phase(0).or_fail()?.to_bits(),
				scalar.to_f64()?.to_bits()
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn a_zero_outer_power_skips_an_unrepresentable_replay_but_checks_all_its_bindings() -> Result<()> {
	let checked = components(usize::MAX)?;
	let mut bindings = Bindings::new::<io::Error>(&checked, InterpreterLimits::default())?;
	let admitted = bindings.admit::<io::Error>(invocation(&checked, 0, &[3.0])?, start())?;
	verify_eq!(admitted.steps(), 18)?;
	verify_eq!(admitted.into_replay().0.lanes().next(), None)?;
	let failed = bindings
		.admit::<io::Error>(invocation(&checked, 1, &[3.0])?, start())
		.err()
		.or_fail()?;
	verify_true!(matches!(failed.cause, RuntimeCause::StepLimit))
}

#[gtest]
fn exact_coefficient_refusal_preserves_the_nested_phase_span() -> Result<()> {
	use crate::{SourceId, SourceMap, SourceSpan, angle, symbolic};
	let mut table = components(1)?.program().clone();
	let parameter = table.angle_parameter(table.slot_id(1))?;
	let theta = Angle::parameter(parameter)?;
	let span = SourceSpan::location(SourceId::new(4), 12..24)?;
	// 2^-15500 is a valid coefficient. Multiplication by the smallest
	// positive subnormal produces a denominator wider than 16,384 bits.
	let fraction = theta.scaled_ratio(
		1.into(),
		std::ops::Shl::shl(dashu_int::IBig::ONE, 15_500usize),
	)?;
	let RoutineBody::Coherent(body) = &mut table.routines.get_mut(1).or_fail()?.body else {
		return fail!("missing phase routine");
	};
	let phase = body.phase.first_mut().or_fail()?;
	phase.angle = RoutineAngle::Expression(fraction);
	phase.span = Some(span);
	let checked = table.verify(CompileLimits::default())?;
	let mut bindings = Bindings::new::<io::Error>(&checked, InterpreterLimits::default())?;
	let failure = bindings
		.admit::<io::Error>(invocation(&checked, 0, &[f64::from_bits(1)])?, start())
		.err()
		.or_fail()?;
	verify_true!(matches!(
		failure.cause,
		RuntimeCause::Angle(angle::Error::Symbolic(symbolic::Error::Exact(
			symbolic::ExactError::CoefficientLimit
		)))
	))?;
	verify_eq!(failure.span.as_deref(), Some(&span))?;
	let diagnostic = failure.diagnostic(&SourceMap::default());
	verify_eq!(diagnostic.occurrence, Some(span))?;
	verify_true!(matches!(
		diagnostic.cause,
		crate::DiagnosticCause::ResourceFailure { .. }
	))?;
	// Changing the actuals in the same workspace allows a fresh admission.
	bindings.admit::<io::Error>(invocation(&checked, 1, &[0.])?, start())?;
	Ok(())
}
