//! The capture boundary rejects invalid uses before the verifier can publish.
use super::bind;
use crate::{
	Angle, KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload, SourceId, SourceSpan,
	classical::{FloatWidth, ScalarType, ScalarValue},
	matrix::UnitaryAdmission,
	quantum::ControlState,
	semantic::CompileLimits,
	ssa::{
		Block, CallModifiers, Captures, CoherentBody, CoherentInstruction, CoherentOperation,
		Instruction, InstructionKind, Interface, LinearType, RepeatCount, Routine, RoutineBody,
		RoutineKind, RoutineProgram, Slot, Terminator, Type,
	},
};
use googletest::prelude::*;
use std::sync::Arc;

fn main_program() -> Result<RoutineProgram> {
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 1, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	let memory = values.allocate(Type::Memory)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let entry = program.block_id(0);
	program.routines.push(Routine {
		id: program.entry,
		name: "main".into(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Effectful,
		body: RoutineBody::ControlFlow { entry },
	});
	program.blocks.push(Block {
		id: entry,
		region: program.entry,
		arguments: vec![memory.clone()],
		linear_arguments: vec![order.clone()],
		instructions: vec![],
		terminator: Some(Terminator::End { memory: memory.id }),
		linear_outputs: vec![order.id],
		predecessors: vec![],
		sealed: true,
	});
	Ok(program)
}

fn scalar_program(index: usize, span: SourceSpan) -> Result<RoutineProgram> {
	let mut program = main_program()?;
	let mut values = program.value_allocator(CompileLimits::default())?;
	let ty = Type::Scalar(ScalarType::Float(FloatWidth::F64));
	program
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.push(Instruction {
			kind: InstructionKind::Capture {
				index,
				ty: ty.clone(),
			},
			results: vec![values.allocate(ty)?],
			linear_operands: vec![],
			linear_results: vec![],
			order: None,
			span: Some(span),
		});
	let block = program.blocks.first_mut().or_fail()?;
	let input = block.linear_arguments.first().or_fail()?.id;
	let output = values.allocate_linear(LinearType::Order)?.id;
	block.instructions.first_mut().or_fail()?.order = Some(crate::ssa::Order { input, output });
	block.linear_outputs = vec![output];
	Ok(program)
}

#[gtest]
fn a_missing_or_mistyped_scalar_reports_its_use() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(2), 7..14)?;
	let captures = Captures {
		scalars: [ScalarValue::boolean(false)].into(),
		..Captures::default()
	};
	for index in [0, usize::MAX] {
		let error = scalar_program(index, span)?
			.verify_with_captures(captures.clone(), CompileLimits::default())
			.err()
			.or_fail()?;
		expect_eq!(error.span, Some(span));
	}
	Ok(())
}

#[gtest]
fn an_angle_must_match_the_actual_scalar_down_to_the_sign_of_zero() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(1), 13..15)?;
	let candidate = scalar_program(0, span)?;
	let bank = |angle| -> Result<Captures> {
		Ok(Captures {
			scalars: [ScalarValue::floating(FloatWidth::F64, -0.0)?].into(),
			exact: Arc::new([(0, angle)].into()),
			..Captures::default()
		})
	};
	let limits = CompileLimits::default();
	let error = candidate
		.clone()
		.verify_with_captures(bank(Angle::pi(0, 1)?)?, limits)
		.err()
		.or_fail()?;
	expect_eq!(error.span, Some(span));
	let root = candidate.entry;
	let bound = candidate.verify_with_captures(bank(Angle::radians(-0.0)?)?, limits)?;
	expect_eq!(bound.program().entry, root);
	let value = bound.captures().scalars.first().or_fail()?.to_f64()?;
	verify_eq!(value.to_bits(), (-0.0_f64).to_bits())
}

fn inactive_payload(width: usize, capture: usize, span: SourceSpan) -> Result<RoutineProgram> {
	let mut program = main_program()?;
	let id = program.routine_id(1);
	let entry = program.block_id(1);
	let mut values = program.value_allocator(CompileLimits::default())?;
	let memory = values.allocate(Type::Memory)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let mut inputs = vec![];
	let mut outputs = vec![];
	for index in 0..width {
		program.slots.push(Slot {
			id: program.slot_id(index),
			region: id,
			name: format!("q{index}"),
			ty: Type::Qubit(1),
			mutable: true,
			interface: Interface::Parameter,
			reference: true,
		});
		inputs.push(values.allocate_linear(LinearType::Qubit)?);
		outputs.push(values.allocate_linear(LinearType::Qubit)?);
	}
	let mut linear_outputs = outputs.iter().map(|q| q.id).collect::<Vec<_>>();
	linear_outputs.push(order.id);
	let item = Instruction {
		kind: InstructionKind::Payload { capture },
		results: vec![],
		linear_operands: inputs.iter().map(|q| q.id).collect(),
		linear_results: outputs,
		order: None,
		span: Some(span),
	};
	inputs.push(order);
	program.routines.push(Routine {
		id,
		name: "library".into(),
		parameters: program.slots.iter().map(|s| s.id).collect(),
		kind: RoutineKind::Effectful,
		result: Type::Void,
		body: RoutineBody::ControlFlow { entry },
	});
	program.blocks.push(Block {
		id: entry,
		region: id,
		arguments: vec![memory.clone()],
		linear_arguments: inputs,
		instructions: vec![item],
		terminator: Some(Terminator::Return {
			value: None,
			memory: memory.id,
		}),
		linear_outputs,
		predecessors: vec![],
		sealed: true,
	});
	Ok(program)
}

fn identity(dim: usize) -> Result<NumericalOperator> {
	Ok(NumericalOperator::from_fn(
		dim,
		MatrixPolicy::default(),
		|r, c| f64::from(r == c).into(),
	)?)
}

fn channel(matrix: NumericalOperator) -> Result<QuantumPayload> {
	Ok(QuantumPayload::Channel(KrausChannel::new(
		vec![matrix],
		-0.0,
		MatrixPolicy::default(),
	)?))
}

fn bank(payload: QuantumPayload) -> Captures {
	Captures {
		quantum: Arc::new([(5, payload)].into()),
		..Captures::default()
	}
}

#[gtest]
fn an_unused_procedure_still_needs_matching_kraus_targets() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(1), 11..21)?;
	let procedure = inactive_payload(1, 5, span)?;
	let limits = CompileLimits::default();
	let bound = procedure
		.clone()
		.verify_with_captures(bank(channel(identity(2)?)?), limits)?;
	let QuantumPayload::Channel(checked) = bound.captures().quantum.get(&5).or_fail()? else {
		return fail!("missing channel");
	};
	expect_eq!(checked.operators().len(), 1);
	expect_eq!(checked.tolerance().to_bits(), (-0.0_f64).to_bits());
	verify_eq!(bound.reachable_channels().count(), 0)?;
	verify_eq!(bound.reachable_matrices().count(), 0)?;
	for captures in [Captures::default(), bank(channel(identity(4)?)?)] {
		let error = procedure
			.clone()
			.verify_with_captures(captures, limits)
			.err()
			.or_fail()?;
		expect_eq!(error.span, Some(span));
	}
	Ok(())
}

fn coherent_matrix(admission: UnitaryAdmission, span: SourceSpan) -> Result<RoutineProgram> {
	let mut program = inactive_payload(3, 5, span)?;
	let mut block = program.blocks.pop().or_fail()?;
	let item = block.instructions.pop().or_fail()?;
	let definition = program.routines.last_mut().or_fail()?;
	definition.kind = RoutineKind::Numerical;
	definition.body = RoutineBody::Coherent(CoherentBody {
		linear_arguments: block.linear_arguments,
		instructions: vec![CoherentInstruction {
			operation: CoherentOperation::Matrix {
				capture: 5,
				admission,
			},
			modifiers: CallModifiers {
				controls: vec![ControlState::Zero, ControlState::One],
				repeat: RepeatCount::ONE.checked_mul(1_000_000)?,
				adjoint: true,
			},
			linear_operands: item.linear_operands,
			linear_results: item.linear_results,
			span: Some(span),
		}],
		linear_outputs: block.linear_outputs,
		..CoherentBody::default()
	});
	Ok(program)
}

fn matrix(matrix: NumericalOperator) -> Captures {
	bank(QuantumPayload::Matrix {
		matrix,
		control_states: Arc::default(),
	})
}

#[gtest]
fn even_an_inactive_coherent_use_requires_a_matching_unsigned_matrix_payload() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(3), 31..41)?;
	let candidate = coherent_matrix(
		UnitaryAdmission {
			tolerance: 0.0,
			residual: 0.0,
		},
		span,
	)?;
	let limits = CompileLimits::default();
	candidate
		.clone()
		.verify_with_captures(matrix(identity(2)?), limits)?;
	for captures in [
		Captures::default(),
		bank(channel(identity(2)?)?),
		bank(QuantumPayload::Matrix {
			matrix: identity(1)?,
			control_states: [true].into(),
		}),
		matrix(identity(4)?),
	] {
		let error = candidate
			.clone()
			.verify_with_captures(captures, limits)
			.err()
			.or_fail()?;
		expect_eq!(error.span, Some(span));
	}
	Ok(())
}

#[gtest]
fn routine_admission_is_recomputed_even_when_the_operator_has_native_evidence() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(1), 27..33)?;
	let policy = MatrixPolicy::default();
	let limits = CompileLimits::default();
	let scaled =
		NumericalOperator::from_fn(
			2,
			policy,
			|r, c| {
				if r == c { 1.25.into() } else { 0.0.into() }
			},
		)?
		.admit_unitary(1.0, policy, 64)?;
	let substituted = matrix(scaled);
	// The new residual is positive and within the original tolerance,
	// so a tolerance-only check would accept the old record.
	let admission = UnitaryAdmission {
		residual: 0.0,
		tolerance: 1.0,
	};
	let original = coherent_matrix(admission, span)?;
	original
		.clone()
		.verify_with_captures(matrix(identity(2)?), limits)?;
	let error = original
		.verify_with_captures(substituted, limits)
		.err()
		.or_fail()?;
	expect_eq!(error.span, Some(span));
	for (residual, tolerance) in [
		(f64::NAN, 0.0),
		(0.0, -1.0),
		(0.0, f64::INFINITY),
		(0.125, 1.0),
	] {
		let invalid = coherent_matrix(
			UnitaryAdmission {
				residual,
				tolerance,
			},
			span,
		)?;
		let error = invalid
			.verify_with_captures(matrix(identity(2)?), limits)
			.err()
			.or_fail()?;
		expect_eq!(error.span, Some(span));
	}
	Ok(())
}

#[gtest]
fn gram_work_is_charged_per_stored_admission_independent_of_repeats() -> Result<()> {
	let first = SourceSpan::location(SourceId::new(1), 1..2)?;
	let second = SourceSpan::location(SourceId::new(1), 3..4)?;
	let limits = CompileLimits::default();
	let mut candidate = coherent_matrix(
		UnitaryAdmission {
			residual: 0.0,
			tolerance: 0.0,
		},
		first,
	)?;
	let mut values = candidate.value_allocator(limits)?;
	let RoutineBody::Coherent(body) = &mut candidate.routines.last_mut().or_fail()?.body else {
		return fail!("expected coherent routine");
	};
	let mut next = body.instructions.first().or_fail()?.clone();
	next.span = Some(second);
	for ((input, result), output) in next
		.linear_operands
		.iter_mut()
		.zip(&mut next.linear_results)
		.zip(&mut body.linear_outputs)
	{
		*input = result.id;
		*result = values.allocate_linear(LinearType::Qubit)?;
		*output = result.id;
	}
	body.instructions.push(next);
	let captures = matrix(identity(2)?);
	// Two Gram products, each costing 16 * 2³.
	bind(candidate.clone(), captures.clone(), limits, 256)?;
	for (allowance, span) in [(127, first), (255, second)] {
		let error = bind(candidate.clone(), captures.clone(), limits, allowance)
			.err()
			.or_fail()?;
		expect_eq!(error.kind, crate::semantic::ErrorKind::Resource);
		expect_eq!(error.span, Some(span));
	}
	Ok(())
}

#[gtest]
fn verification_needs_one_gram_buffer_beyond_the_retained_shared_matrices() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(6), 5..9)?;
	let candidate = coherent_matrix(
		UnitaryAdmission {
			residual: 0.0,
			tolerance: 0.0,
		},
		span,
	)?;
	let plain = identity(2)?;
	let bytes = plain.bytes();
	let admitted = plain
		.clone()
		.admit_unitary(0.0, MatrixPolicy::default(), 64)?;
	let pair = |other| Captures {
		quantum: Arc::new(
			[
				(
					5,
					QuantumPayload::Matrix {
						matrix: plain.clone(),
						control_states: Arc::default(),
					},
				),
				(9, other),
			]
			.into(),
		),
		..Captures::default()
	};
	let limits = CompileLimits::default();
	let shared = pair(channel(admitted)?);
	let bound = bind(candidate.clone(), shared.clone(), limits, 128)?;
	let exact = CompileLimits {
		storage_bytes: bound.capture_bytes().checked_add(bytes).or_fail()?,
		..limits
	};
	bind(candidate.clone(), shared.clone(), exact, 128)?;
	let short = CompileLimits {
		storage_bytes: exact.storage_bytes.checked_sub(1).or_fail()?,
		..exact
	};
	let error = bind(candidate.clone(), shared, short, 128)
		.err()
		.or_fail()?;
	expect_eq!(error.span, Some(span));
	expect_eq!(
		error.resource.or_fail()?.resource,
		crate::diagnostic::ResourceKind::StorageBytes
	);
	// Numerically identical entries in another allocation need their own padded storage.
	let separate = pair(channel(identity(2)?)?);
	let distinct = bind(candidate.clone(), separate.clone(), limits, 128)?;
	expect_eq!(distinct.capture_bytes(), exact.storage_bytes);
	verify_true!(bind(candidate, separate, exact, 128).is_err())
}

#[gtest]
fn the_exact_angle_source_and_its_replay_both_need_storage() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(2), 19..30)?;
	let program = scalar_program(0, span)?;
	let captures = Captures {
		scalars: [ScalarValue::floating(
			FloatWidth::F64,
			std::f64::consts::FRAC_PI_2,
		)?]
		.into(),
		exact: Arc::new([(0, Angle::pi(1, 2)?)].into()),
		..Captures::default()
	};
	let limits = CompileLimits::default();
	let bound = bind(program.clone(), captures.clone(), limits, 0)?;
	let retained = CompileLimits {
		storage_bytes: bound.capture_bytes(),
		..limits
	};
	let error = bind(program.clone(), captures.clone(), retained, 0)
		.err()
		.or_fail()?;
	expect_eq!(error.span, Some(span));
	let requested = usize::try_from(error.resource.or_fail()?.requested)?;
	let exact = CompileLimits {
		storage_bytes: requested,
		..limits
	};
	bind(program.clone(), captures.clone(), exact, 0)?;
	let short = CompileLimits {
		storage_bytes: requested.checked_sub(1).or_fail()?,
		..limits
	};
	verify_true!(bind(program, captures, short, 0).is_err())
}

#[gtest]
fn raw_controls_keep_their_order_and_routine_admission_never_grants_native_evidence() -> Result<()>
{
	let span = SourceSpan::location(SourceId::new(1), 11..21)?;
	let limits = CompileLimits::default();
	let raw = inactive_payload(3, 5, span)?;
	let plain = identity(2)?;
	let admitted = plain
		.clone()
		.admit_unitary(0.0, MatrixPolicy::default(), 64)?;
	let evidence = admitted.evidence_identity();
	let captures = bank(QuantumPayload::Matrix {
		matrix: admitted,
		control_states: [false, true].into(),
	});
	let bound = raw.clone().verify_with_captures(captures, limits)?;
	let QuantumPayload::Matrix {
		matrix: operator,
		control_states: signs,
	} = bound.captures().quantum.get(&5).or_fail()?
	else {
		return fail!("expected a raw matrix");
	};
	expect_eq!(operator.evidence_identity(), evidence);
	expect_eq!(signs.as_ref(), &[false, true]);
	expect_eq!(bound.reachable_channels().count(), 0);
	let mismatch = raw
		.verify_with_captures(matrix(plain.clone()), limits)
		.err()
		.or_fail()?;
	expect_eq!(mismatch.span, Some(span));
	let mut candidate = coherent_matrix(
		UnitaryAdmission {
			tolerance: 0.0,
			residual: 0.0,
		},
		span,
	)?;
	candidate.entry = candidate.routine_id(1);
	let bound = candidate.verify_with_captures(matrix(plain.clone()), limits)?;
	let (_, op, signs) = bound.reachable_matrices().next().or_fail()?;
	expect_true!(signs.is_empty());
	expect_true!(op.unitary_evidence().is_none());
	verify_eq!(op.storage(), plain.storage())
}

#[gtest]
fn unused_angle_evidence_cannot_reinterpret_a_boolean_or_erase_a_parameter() -> Result<()> {
	let program = main_program()?;
	let id = program.angle_parameter(program.slot_id(usize::MAX))?;
	let parameter = Angle::parameter(id)?;
	let cancelled = parameter.added(&parameter.negated()?)?;
	let zero = ScalarValue::floating(FloatWidth::F64, 0.0)?;
	for (index, scalar, source) in [
		(0, ScalarValue::boolean(false), Angle::pi(0, 1)?),
		(0, zero, cancelled),
		(usize::MAX, zero, Angle::pi(0, 1)?),
	] {
		let bank = Captures {
			scalars: [scalar].into(),
			exact: Arc::new([(index, source)].into()),
			..Captures::default()
		};
		verify_true!(
			program
				.clone()
				.verify_with_captures(bank, CompileLimits::default())
				.is_err()
		)?;
	}
	Ok(())
}

#[gtest]
fn requirements_follow_actual_payload_kinds_and_skip_zero_calls() -> Result<()> {
	let limits = CompileLimits::default();
	let span = SourceSpan::location(SourceId::new(1), 2..8)?;
	let mut program = inactive_payload(1, 5, span)?;
	let mut values = program.value_allocator(limits)?;
	let slot = program.slot_id(1);
	let callee = program.routine_id(1);
	program.slots.push(Slot {
		id: slot,
		region: program.entry,
		name: "local".into(),
		ty: Type::Qubit(1),
		interface: Interface::Local,
		mutable: true,
		reference: false,
	});
	let q = values.allocate_linear(LinearType::Qubit)?;
	let result = values.allocate_linear(LinearType::Qubit)?;
	let main = program.blocks.first_mut().or_fail()?;
	main.linear_outputs.insert(0, result.id);
	main.instructions.push(Instruction {
		kind: InstructionKind::Allocate { slot },
		linear_operands: vec![],
		linear_results: vec![q.clone()],
		results: vec![],
		span: None,
		order: None,
	});
	main.instructions.push(Instruction {
		kind: InstructionKind::Call {
			region: callee,
			arguments: vec![crate::ssa::CallArgument::Quantum],
			modifiers: CallModifiers::default(),
			memory: None,
		},
		linear_operands: vec![q.id],
		linear_results: vec![result],
		results: vec![],
		span: None,
		order: None,
	});
	let matrix_bank = matrix(identity(2)?);
	let channel_bank = bank(channel(identity(2)?)?);
	let checked = program.clone().verify_with_captures(matrix_bank, limits)?;
	verify_true!(checked.requirements().matrix())?;
	verify_false!(checked.requirements().channel())?;
	verify_eq!(checked.reachable_matrices().next().or_fail()?.0, 5)?;
	let checked = program
		.clone()
		.verify_with_captures(channel_bank.clone(), limits)?;
	verify_true!(checked.requirements().channel())?;
	verify_false!(checked.requirements().matrix())?;
	verify_eq!(checked.reachable_channels().next().or_fail()?.0, 5)?;
	let site = program
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.last_mut()
		.or_fail()?;
	let InstructionKind::Call { modifiers, .. } = &mut site.kind else {
		return fail!("missing call");
	};
	modifiers.repeat = crate::ssa::Repetition::Fixed(RepeatCount::ONE.checked_mul(0)?);
	verify_true!(program.clone().verify(limits).is_err())?;
	let checked = program.verify_with_captures(channel_bank, limits)?;
	verify_false!(checked.requirements().channel())?;
	verify_eq!(checked.reachable_channels().count(), 0)
}

#[gtest]
fn coherent_matrix_checks_apply_at_zero_and_are_shared_across_repeats() -> Result<()> {
	let limits = CompileLimits::default();
	let span = SourceSpan::location(SourceId::new(1), 27..33)?;
	let mut program = coherent_matrix(
		UnitaryAdmission {
			residual: 0.0,
			tolerance: 0.0,
		},
		span,
	)?;
	program.entry = program.routine_id(1);
	let captures = matrix(identity(2)?);
	let checked = program
		.clone()
		.verify_with_captures(captures.clone(), limits)?;
	verify_true!(checked.requirements().matrix())?;
	let (_, operator, _) = checked.reachable_matrices().next().or_fail()?;
	verify_true!(operator.unitary_evidence().is_none())?;
	let RoutineBody::Coherent(body) = &mut program.routines.last_mut().or_fail()?.body else {
		return fail!("expected coherent body");
	};
	body.instructions.first_mut().or_fail()?.modifiers.repeat = RepeatCount::ONE.checked_mul(0)?;
	verify_eq!(
		program.clone().verify(limits).err().or_fail()?.span,
		Some(span)
	)?;
	let checked = program.verify_with_captures(captures, limits)?;
	verify_false!(checked.requirements().matrix())?;
	verify_eq!(checked.reachable_matrices().count(), 0)
}

#[gtest]
fn public_admission_charges_capture_source_work_and_retained_storage() -> Result<()> {
	let span = SourceSpan::location(SourceId::new(1), 31..33)?;
	let program = scalar_program(0, span)?;
	let captures = Captures {
		scalars: [ScalarValue::floating(
			FloatWidth::F64,
			std::f64::consts::PI,
		)?]
		.into(),
		exact: Arc::new([(0, Angle::pi(1, 1)?)].into()),
		..Captures::default()
	};
	// One routine, one memory argument, one capture and its result, two
	// order definitions, and one source node in the supplied bank.
	let limits = CompileLimits {
		nodes: 7,
		..CompileLimits::default()
	};
	let published = program
		.clone()
		.verify_with_captures(captures.clone(), limits)?;
	let retained = published.retained_bytes();
	verify_gt!(retained, program.retained_bytes()?)?;
	let work = CompileLimits { nodes: 6, ..limits };
	let err = program
		.clone()
		.verify_with_captures(captures.clone(), work)
		.err()
		.or_fail()?;
	verify_eq!(err.span, Some(span))?;
	verify_eq!(
		err.resource.or_fail()?.resource,
		crate::diagnostic::ResourceKind::CompileNodes
	)?;
	let mut low = retained;
	let mut high = limits.storage_bytes;
	while low < high {
		let middle = low.midpoint(high);
		let limits = CompileLimits {
			storage_bytes: middle,
			..limits
		};
		if program
			.clone()
			.verify_with_captures(captures.clone(), limits)
			.is_ok()
		{
			high = middle;
		} else {
			low = middle.checked_add(1).or_fail()?;
		}
	}
	program.clone().verify_with_captures(
		captures.clone(),
		CompileLimits {
			storage_bytes: high,
			..limits
		},
	)?;
	let short = CompileLimits {
		storage_bytes: high.checked_sub(1).or_fail()?,
		..limits
	};
	let err = program
		.verify_with_captures(captures, short)
		.err()
		.or_fail()?;
	verify_eq!(err.span, Some(span))?;
	verify_eq!(
		err.resource.or_fail()?.resource,
		crate::diagnostic::ResourceKind::StorageBytes
	)
}
