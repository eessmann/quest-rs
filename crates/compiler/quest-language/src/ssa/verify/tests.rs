//! Hand-edited candidates at the public routine verification boundary.
mod coherent;
use crate::{
	classical::{FloatWidth, ScalarType},
	quantum::ControlState,
	semantic::CompileLimits,
	ssa::{
		Block, CallArgument, CallModifiers, CoherentBody, Instruction, InstructionKind as K,
		Interface, LinearType, Order, PhaseTerm, Place, RepeatCount, Routine, RoutineAngle,
		RoutineBody, RoutineKind, RoutineProgram, Slot, Terminator, Type,
	},
};
use googletest::prelude::*;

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

#[gtest]
fn main_requires_an_entry_owned_by_the_same_program() -> Result<()> {
	let mut program = main_program()?;
	program.clone().verify(CompileLimits::default())?;
	program.entry = main_program()?.entry;
	verify_true!(program.verify(CompileLimits::default()).is_err())
}

fn coherent_root() -> Result<RoutineProgram> {
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 0, 2, limits)?;
	let mut values = program.value_allocator(limits)?;
	let q = values.allocate_linear(LinearType::Qubit)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let theta = program.slot_id(0);
	let wire = program.slot_id(1);
	program.slots.push(Slot {
		id: theta,
		region: program.entry,
		name: "theta".into(),
		ty: Type::Scalar(ScalarType::Float(FloatWidth::F64)),
		interface: Interface::Parameter,
		mutable: false,
		reference: false,
	});
	program.slots.push(Slot {
		id: wire,
		region: program.entry,
		name: "q".into(),
		ty: Type::Qubit(1),
		interface: Interface::Parameter,
		mutable: true,
		reference: true,
	});
	program.routines.push(Routine {
		id: program.entry,
		name: "identity".into(),
		parameters: vec![theta, wire],
		kind: RoutineKind::Unitary,
		result: Type::Void,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: vec![q.id, order.id],
			linear_arguments: vec![q, order],
			..CoherentBody::default()
		}),
	});
	Ok(program)
}

#[gtest]
fn only_a_coherent_root_can_take_formals_and_it_cannot_have_program_io() -> Result<()> {
	let mut root = coherent_root()?;
	let limits = CompileLimits::default();
	root.clone().verify(limits)?;
	root.slots.push(Slot {
		id: root.slot_id(2),
		region: root.entry,
		name: "unused".into(),
		ty: Type::Scalar(ScalarType::Bool),
		interface: Interface::Input,
		mutable: false,
		reference: false,
	});
	verify_true!(root.verify(limits).is_err())?;

	let mut main = main_program()?;
	let id = main.slot_id(0);
	main.slots.push(Slot {
		id,
		region: main.entry,
		name: "p".into(),
		ty: Type::Scalar(ScalarType::Bool),
		interface: Interface::Parameter,
		mutable: false,
		reference: false,
	});
	main.routines.first_mut().or_fail()?.parameters.push(id);
	verify_true!(main.verify(limits).is_err())
}

fn with_bindings() -> Result<RoutineProgram> {
	let mut program = coherent_root()?;
	let mut values = program.value_allocator(CompileLimits::default())?;
	let memory = values.allocate(Type::Memory)?;
	let scalar = Type::Scalar(ScalarType::Float(FloatWidth::F64));
	let theta = values.allocate(scalar.clone())?;
	let radians = values.allocate(scalar)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let after = values.allocate_linear(LinearType::Order)?;
	let entry = program.block_id(0);
	let RoutineBody::Coherent(body) = &mut program.routines.first_mut().or_fail()?.body else {
		return Err(std::io::Error::other("expected coherent root").into());
	};
	body.bindings = Some(entry);
	body.phase.push(PhaseTerm {
		before_instruction: 0,
		angle: RoutineAngle::Value(radians.id),
		adjoint: false,
		repeat: RepeatCount::ONE,
		span: None,
	});
	program.blocks.push(Block {
		id: entry,
		region: program.entry,
		arguments: vec![memory.clone()],
		linear_arguments: vec![order.clone()],
		instructions: vec![
			Instruction {
				kind: K::Load {
					place: Place {
						slot: program.slot_id(0),
						indices: vec![],
					},
					memory: memory.id,
				},
				results: vec![theta.clone()],
				linear_operands: vec![],
				linear_results: vec![],
				order: None,
				span: None,
			},
			Instruction {
				kind: K::GateParameter { value: theta.id },
				results: vec![radians],
				linear_operands: vec![],
				linear_results: vec![],
				order: Some(Order {
					input: order.id,
					output: after.id,
				}),
				span: None,
			},
		],
		terminator: Some(Terminator::Return {
			value: None,
			memory: memory.id,
		}),
		linear_outputs: vec![after.id],
		predecessors: vec![],
		sealed: true,
	});
	Ok(program)
}

#[gtest]
fn caller_arithmetic_requires_order_even_when_the_prior_token_still_reaches_return() -> Result<()> {
	let mut program = with_bindings()?;
	let limits = CompileLimits::default();
	program.clone().verify(limits)?;
	let block = program.blocks.first_mut().or_fail()?;
	let check = block.instructions.last_mut().or_fail()?;
	block.linear_outputs = vec![check.order.take().or_fail()?.input];
	verify_true!(program.verify(limits).is_err())
}

#[gtest]
fn bindings_must_be_a_single_attached_block_of_scalar_work() -> Result<()> {
	let original = with_bindings()?;
	let limits = CompileLimits::default();
	original.clone().verify(limits)?;
	let mut broken = original.clone();
	let RoutineBody::Coherent(body) = &mut broken.routines.first_mut().or_fail()?.body else {
		return fail!("expected coherent root");
	};
	body.bindings = None;
	verify_true!(broken.verify(limits).is_err())?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let theta = block
		.instructions
		.first()
		.or_fail()?
		.results
		.first()
		.or_fail()?
		.id;
	block.instructions.push(Instruction {
		kind: K::Gate {
			gate: crate::GateKind::GlobalPhase,
			arguments: vec![theta],
			modifiers: CallModifiers::default(),
		},
		results: vec![],
		linear_operands: vec![],
		linear_results: vec![],
		order: None,
		span: None,
	});
	verify_true!(broken.verify(limits).is_err())?;
	let mut broken = original;
	let mut values = broken.value_allocator(limits)?;
	let memory = values.allocate(Type::Memory)?;
	let order = values.allocate_linear(LinearType::Order)?;
	broken.blocks.push(Block {
		id: broken.block_id(1),
		region: broken.entry,
		arguments: vec![memory.clone()],
		linear_arguments: vec![order.clone()],
		instructions: vec![],
		terminator: Some(Terminator::Return {
			value: None,
			memory: memory.id,
		}),
		linear_outputs: vec![order.id],
		predecessors: vec![],
		sealed: true,
	});
	verify_true!(broken.verify(limits).is_err())
}

#[gtest]
fn budget_covers_the_inline_body_its_binding_block_and_verifier_scratch() -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let candidate = || -> Result<RoutineProgram> {
		let mut program = with_bindings()?;
		program
			.blocks
			.first_mut()
			.or_fail()?
			.linear_outputs
			.reserve(512);
		Ok(program)
	};
	let limits = CompileLimits {
		// One routine, two blocks, two formals. Two instructions produce
		// two scalars, with one memory argument, four linear definitions
		// and one phase contribution.
		blocks: 2,
		slots: 2,
		nodes: 11,
		qubits: 1,
		..CompileLimits::default()
	};
	let mut low = candidate()?.retained_bytes()?;
	let mut bytes = limits.storage_bytes;
	verify_true!(
		candidate()?
			.verify(CompileLimits {
				storage_bytes: low,
				..limits
			})
			.is_err()
	)?;
	while low < bytes {
		let middle = low.midpoint(bytes);
		if candidate()?
			.verify(CompileLimits {
				storage_bytes: middle,
				..limits
			})
			.is_ok()
		{
			bytes = middle;
		} else {
			low = middle.checked_add(1).or_fail()?;
		}
	}
	let exact = CompileLimits {
		storage_bytes: bytes,
		..limits
	};
	candidate()?.verify(exact)?;
	for (short, resource) in [
		(
			CompileLimits { blocks: 1, ..exact },
			ResourceKind::CompileBlocks,
		),
		(
			CompileLimits { nodes: 10, ..exact },
			ResourceKind::CompileNodes,
		),
		(
			CompileLimits { slots: 1, ..exact },
			ResourceKind::CompileSlots,
		),
		(CompileLimits { qubits: 0, ..exact }, ResourceKind::Qubits),
		(
			CompileLimits {
				storage_bytes: bytes.checked_sub(1).or_fail()?,
				..exact
			},
			ResourceKind::StorageBytes,
		),
	] {
		let Err(error) = candidate()?.verify(short) else {
			return fail!("accepted short {resource:?} allowance");
		};
		verify_eq!(error.resource.or_fail()?.resource, resource)?;
	}
	Ok(())
}

// An uncalled procedure invokes the coherent root on one wire under
// negative control, then passes its array by reference to another procedure.
fn procedures() -> Result<RoutineProgram> {
	let mut program = coherent_root()?;
	let mut values = program.value_allocator(CompileLimits::default())?;
	let caller = program.routine_id(1);
	let sink = program.routine_id(2);
	let buffer = program.slot_id(4);
	let array = Type::Array {
		element: ScalarType::Bool,
		dimensions: vec![2],
	};
	for (region, name, ty) in [
		(caller, "target", Type::Qubit(1)),
		(caller, "control", Type::Qubit(1)),
		(caller, "buffer", array.clone()),
		(sink, "parameter", array),
	] {
		program.slots.push(Slot {
			id: program.slot_id(program.slots.len()),
			region,
			name: name.into(),
			ty,
			mutable: true,
			reference: true,
			interface: Interface::Parameter,
		});
	}
	for (id, name, parameters) in [
		(
			caller,
			"caller",
			vec![program.slot_id(2), program.slot_id(3), buffer],
		),
		(sink, "sink", vec![program.slot_id(5)]),
	] {
		let entry = program.block_id(program.blocks.len());
		program.routines.push(Routine {
			id,
			name: name.into(),
			parameters,
			kind: RoutineKind::Effectful,
			result: Type::Void,
			body: RoutineBody::ControlFlow { entry },
		});
		let memory = values.allocate(Type::Memory)?;
		let token = values.allocate_linear(LinearType::Order)?;
		program.blocks.push(Block {
			id: entry,
			region: id,
			arguments: vec![memory.clone()],
			linear_outputs: vec![token.id],
			linear_arguments: vec![token],
			terminator: Some(Terminator::Return {
				value: None,
				memory: memory.id,
			}),
			predecessors: vec![],
			instructions: vec![],
			sealed: true,
		});
	}
	Ok(program)
}

fn mixed_calls() -> Result<RoutineProgram> {
	let mut program = procedures()?;
	let mut values = program.value_allocator(CompileLimits::default())?;
	let sink = program.routine_id(2);
	let buffer = program.slot_id(4);
	let block = program.blocks.first_mut().or_fail()?;
	let q = values.allocate_linear(LinearType::Qubit)?;
	let c = values.allocate_linear(LinearType::Qubit)?;
	let new_q = values.allocate_linear(LinearType::Qubit)?;
	let new_c = values.allocate_linear(LinearType::Qubit)?;
	let order = block.linear_arguments.pop().or_fail()?;
	let after = values.allocate_linear(LinearType::Order)?;
	let theta = crate::classical::ScalarValue::parse_number("0.25")?;
	let angle = values.allocate(Type::Scalar(theta.ty()))?;
	let updated = values.allocate(Type::Memory)?;
	block.instructions.push(Instruction {
		kind: K::Constant(theta),
		results: vec![angle.clone()],
		linear_operands: vec![],
		linear_results: vec![],
		order: None,
		span: None,
	});
	block.instructions.push(Instruction {
		kind: K::Call {
			region: program.entry,
			memory: None,
			arguments: vec![CallArgument::Value(angle.id), CallArgument::Quantum],
			modifiers: CallModifiers {
				controls: vec![ControlState::Zero],
				adjoint: true,
				repeat: crate::ssa::Repetition::Fixed(RepeatCount::ONE.checked_mul(1_000_000)?),
			},
		},
		results: vec![],
		linear_operands: vec![q.id, c.id],
		linear_results: vec![new_q.clone(), new_c.clone()],
		order: None,
		span: None,
	});
	block.instructions.push(Instruction {
		kind: K::Call {
			region: sink,
			arguments: vec![CallArgument::Reference {
				place: Place {
					slot: buffer,
					indices: vec![],
				},
				mutable: true,
			}],
			modifiers: CallModifiers::default(),
			memory: Some(block.arguments.first().or_fail()?.id),
		},
		results: vec![updated.clone()],
		linear_operands: vec![],
		linear_results: vec![],
		order: Some(Order {
			input: order.id,
			output: after.id,
		}),
		span: None,
	});
	block.terminator = Some(Terminator::Return {
		value: None,
		memory: updated.id,
	});
	block.linear_arguments = vec![q, c, order];
	block.linear_outputs = vec![new_q.id, new_c.id, after.id];
	Ok(program)
}

#[gtest]
fn inactive_counted_calls_check_every_factor_before_cancellation() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		ssa::{
			PowerFactor::{Known, Value},
			Repetition,
		},
	};
	let limits = CompileLimits::default();
	let mut candidate = mixed_calls()?;
	let mut values = candidate.value_allocator(limits)?;
	let block = candidate.blocks.first_mut().or_fail()?;
	let angle = block
		.instructions
		.first()
		.or_fail()?
		.results
		.first()
		.or_fail()?
		.id;
	let mut factor = |value: ScalarValue| -> Result<_> {
		let result = values.allocate(Type::Scalar(value.ty()))?;
		let id = result.id;
		block.instructions.insert(
			0,
			Instruction {
				kind: K::Constant(value),
				results: vec![result],
				linear_operands: vec![],
				linear_results: vec![],
				order: None,
				span: None,
			},
		);
		Ok(Value(id))
	};
	let signed = factor(ScalarValue::signed(Width::new(64)?, -1)?)?;
	let unsigned = factor(ScalarValue::unsigned(Width::new(64)?, 2)?)?;
	// A defined integer from later in the block still cannot supply
	// a factor at this call.
	let value = ScalarValue::unsigned(Width::new(64)?, 5)?;
	let later = values.allocate(Type::Scalar(value.ty()))?;
	block.instructions.push(Instruction {
		kind: K::Constant(value),
		results: vec![later.clone()],
		linear_operands: vec![],
		linear_results: vec![],
		order: None,
		span: None,
	});
	let check = |kind, factors| -> Result<_> {
		let mut program = candidate.clone();
		program.routines.first_mut().or_fail()?.kind = kind;
		let modifiers = program
			.blocks
			.iter_mut()
			.flat_map(|b| &mut b.instructions)
			.find_map(|i| match &mut i.kind {
				K::Call {
					region, modifiers, ..
				} if *region == program.entry => Some(modifiers),
				_ => None,
			})
			.or_fail()?;
		modifiers.repeat = Repetition::Loop(factors);
		Ok(program.verify(limits))
	};
	check(RoutineKind::Unitary, vec![signed, Known(-2)])??;
	check(RoutineKind::Numerical, vec![unsigned, Known(3)])??;
	for factors in [
		vec![],
		vec![Known(3)],
		vec![unsigned, Known(i128::MAX)],
		vec![Value(angle)],
		vec![Value(later.id)],
		vec![unsigned, Value(angle)],
	] {
		verify_true!(check(RoutineKind::Unitary, factors)?.is_err())?;
	}
	for factors in [
		vec![signed, signed],
		vec![Known(0), unsigned, Known(-1)],
		vec![Known(0), signed],
	] {
		verify_true!(check(RoutineKind::Numerical, factors)?.is_err())?;
	}
	Ok(())
}

#[gtest]
fn inactive_calls_require_ordered_references_owned_destinations_and_positional_returns()
-> Result<()> {
	let original = mixed_calls()?;
	let limits = CompileLimits::default();
	original.clone().verify(limits)?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let call = block.instructions.last_mut().or_fail()?;
	*block.linear_outputs.last_mut().or_fail()? = call.order.take().or_fail()?.input;
	verify_true!(broken.verify(limits).is_err())?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let [target, control, _] = block.linear_outputs.as_mut_slice() else {
		return fail!("missing caller output");
	};
	std::mem::swap(target, control);
	verify_true!(broken.verify(limits).is_err())?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let K::Call { region, .. } = &mut block.instructions.get_mut(1).or_fail()?.kind else {
		return fail!("missing coherent call");
	};
	*region = coherent_root()?.entry;
	verify_true!(broken.verify(limits).is_err())?;

	let mut broken = original;
	let block = broken.blocks.first_mut().or_fail()?;
	let K::Call { modifiers, .. } = &mut block.instructions.last_mut().or_fail()?.kind else {
		return fail!("missing effectful call");
	};
	modifiers.adjoint = true;
	verify_true!(broken.verify(limits).is_err())
}

#[gtest]
fn zero_repetitions_can_pass_memory_but_cannot_supply_a_procedure_result() -> Result<()> {
	let limits = CompileLimits::default();
	let mut program = mixed_calls()?;
	let zero = RepeatCount::ONE.checked_mul(0)?;
	let call = program
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.last_mut()
		.or_fail()?;
	let K::Call { modifiers, .. } = &mut call.kind else {
		return fail!("missing procedure call");
	};
	modifiers.repeat = crate::ssa::Repetition::Fixed(zero);
	program.clone().verify(limits)?;

	let mut values = program.value_allocator(limits)?;
	let result = Type::Scalar(ScalarType::Bool);
	program.routines.last_mut().or_fail()?.result = result.clone();
	let value = values.allocate(result.clone())?;
	let sink = program.blocks.last_mut().or_fail()?;
	sink.instructions.push(Instruction {
		kind: K::Constant(crate::classical::ScalarValue::boolean(true)),
		results: vec![value.clone()],
		linear_operands: vec![],
		linear_results: vec![],
		order: None,
		span: None,
	});
	sink.terminator = Some(Terminator::Return {
		value: Some(value.id),
		memory: sink.arguments.first().or_fail()?.id,
	});
	let call = program
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.last_mut()
		.or_fail()?;
	call.results.insert(0, values.allocate(result)?);
	verify_true!(program.clone().verify(limits).is_err())?;

	let call = program
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.last_mut()
		.or_fail()?;
	let K::Call { modifiers, .. } = &mut call.kind else {
		return fail!("missing procedure call");
	};
	modifiers.repeat = crate::ssa::Repetition::Fixed(RepeatCount::ONE.checked_mul(3)?);
	let result = call.results.first().or_fail()?.id;
	verify_eq!(
		program
			.verify(limits)?
			.last_invocation(result)
			.or_fail()?
			.get(),
		3
	)?;
	Ok(())
}

#[gtest]
fn only_an_unchanged_publication_keeps_its_identity_and_captures() -> Result<()> {
	use crate::ssa::Captures;
	use crate::{Angle, classical::ScalarValue};
	let limits = CompileLimits::default();
	let mut program = with_bindings()?;
	let block = program.blocks.first_mut().or_fail()?;
	let first = block.instructions.first_mut().or_fail()?;
	first.kind = K::Capture {
		index: 0,
		ty: first.results.first().or_fail()?.ty.clone(),
	};
	let mut values = program.value_allocator(limits)?;
	let block = program.blocks.first_mut().or_fail()?;
	let input = block.linear_arguments.last().or_fail()?.id;
	let output = values.allocate_linear(LinearType::Order)?.id;
	block.instructions.first_mut().or_fail()?.order = Some(Order { input, output });
	block
		.instructions
		.last_mut()
		.or_fail()?
		.order
		.as_mut()
		.or_fail()?
		.input = output;

	let captures = |radians: f64, exact: Angle| -> Result<Captures> {
		Ok(Captures {
			scalars: [ScalarValue::floating(FloatWidth::F64, radians)?].into(),
			exact: std::sync::Arc::new([(0, exact)].into()),
			..Captures::default()
		})
	};
	verify_true!(program.clone().verify(limits).is_err())?;
	let first = program
		.clone()
		.verify_with_captures(captures(-0.0, Angle::radians(-0.0)?)?, limits)?;
	let clone = first.clone();
	verify_eq!(clone.snapshot(), first.snapshot())?;
	verify_true!(
		program
			.clone()
			.verify_with_captures(captures(-0.0, Angle::pi(0, 1)?)?, limits)
			.is_err()
	)?;
	let next = program.verify_with_captures(captures(0.0, Angle::pi(0, 1)?)?, limits)?;
	verify_ne!(clone.snapshot(), next.snapshot())?;
	verify_eq!(
		clone
			.captures()
			.scalars
			.first()
			.or_fail()?
			.to_f64()?
			.to_bits(),
		(-0.0_f64).to_bits()
	)?;
	verify_eq!(
		next.captures()
			.scalars
			.first()
			.or_fail()?
			.to_f64()?
			.to_bits(),
		0
	)?;
	Ok(())
}

fn shared_chain(depth: usize) -> Result<RoutineProgram> {
	use crate::ssa::{CoherentInstruction, CoherentOperation, RoutineBinding};
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(depth, 0, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	for index in 0..depth {
		let order = values.allocate_linear(LinearType::Order)?;
		let next = index.checked_add(1).or_fail()?;
		let mut body = CoherentBody {
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			..CoherentBody::default()
		};
		if next < depth {
			let child = RoutineBinding {
				routine: program.routine_id(next),
				wires: vec![],
				angles: vec![],
			};
			body.instructions.push(CoherentInstruction {
				operation: CoherentOperation::Conjugation {
					outside: child.clone(),
					middle: child,
				},
				modifiers: CallModifiers::default(),
				linear_operands: vec![],
				linear_results: vec![],
				span: None,
			});
		}
		program.routines.push(Routine {
			id: program.routine_id(index),
			name: format!("f{index}"),
			kind: RoutineKind::Unitary,
			result: Type::Void,
			parameters: vec![],
			body: RoutineBody::Coherent(body),
		});
	}
	Ok(program)
}

#[gtest]
fn frame_limit_counts_stored_frames_without_unrolling_shared_paths() -> Result<()> {
	use crate::{diagnostic::ResourceKind, semantic::ErrorKind, ssa::CoherentOperation};
	let limits = CompileLimits {
		call_depth: 2048,
		..CompileLimits::default()
	};
	let mut program = shared_chain(2048)?;
	program.entry = program.routine_id(2047);
	let checked = program.clone().verify(limits)?;
	verify_eq!(checked.call_frames(program.entry), Some(1))?;
	verify_eq!(checked.call_frames(program.routine_id(0)), Some(2048))?;
	let short = CompileLimits {
		call_depth: 2047,
		..limits
	};
	let error = program.clone().verify(short).err().or_fail()?;
	let usage = error.resource.or_fail()?;
	verify_eq!(usage.resource, ResourceKind::CallFrames)?;
	verify_eq!(usage.requested, 2048)?;
	// The entry is a leaf. An unreachable zero-repeat edge still closes a cycle.
	let start = program.routine_id(0);
	let RoutineBody::Coherent(body) = &mut program.routines.get_mut(2046).or_fail()?.body else {
		return fail!("expected coherent child");
	};
	let site = body.instructions.first_mut().or_fail()?;
	site.modifiers.repeat = RepeatCount::ONE.checked_mul(0)?;
	let CoherentOperation::Conjugation { middle, .. } = &mut site.operation else {
		return fail!("expected conjugation");
	};
	middle.routine = start;
	verify_eq!(
		program.verify(limits).err().or_fail()?.kind,
		ErrorKind::ControlFlow
	)
}
