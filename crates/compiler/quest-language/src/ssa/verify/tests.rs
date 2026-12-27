//! Hand-edited routine candidates. Exercise acceptance only, without minting
//! an executable while the whole-table verifier is under construction.
mod coherent;
use super::control_flow;
use crate::{
	classical::{FloatWidth, ScalarType},
	quantum::ControlState,
	semantic::CompileLimits,
	ssa::{
		Block, CallArgument, CallModifiers, CoherentBody, Instruction, InstructionKind as K,
		Interface, LinearType, Order, PhaseTerm, Place, RepeatCount, Routine, RoutineAngle,
		RoutineBody, RoutineId, RoutineKind, RoutineProgram, Slot, Terminator, Type,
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
	control_flow::<RoutineId>(&program, CompileLimits::default())?;
	program.entry = main_program()?.entry;
	verify_true!(control_flow::<RoutineId>(&program, CompileLimits::default()).is_err())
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
	control_flow::<RoutineId>(&root, limits)?;
	root.slots.push(Slot {
		id: root.slot_id(2),
		region: root.entry,
		name: "unused".into(),
		ty: Type::Scalar(ScalarType::Bool),
		interface: Interface::Input,
		mutable: false,
		reference: false,
	});
	verify_true!(control_flow::<RoutineId>(&root, limits).is_err())?;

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
	verify_true!(control_flow::<RoutineId>(&main, limits).is_err())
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
	control_flow::<RoutineId>(&program, limits)?;
	let block = program.blocks.first_mut().or_fail()?;
	let check = block.instructions.last_mut().or_fail()?;
	block.linear_outputs = vec![check.order.take().or_fail()?.input];
	verify_true!(control_flow::<RoutineId>(&program, limits).is_err())
}

#[gtest]
fn bindings_must_be_a_single_attached_block_of_scalar_work() -> Result<()> {
	let original = with_bindings()?;
	let limits = CompileLimits::default();
	control_flow::<RoutineId>(&original, limits)?;
	let mut broken = original.clone();
	let RoutineBody::Coherent(body) = &mut broken.routines.first_mut().or_fail()?.body else {
		return fail!("expected coherent root");
	};
	body.bindings = None;
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())?;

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
			modifiers: vec![],
		},
		results: vec![],
		linear_operands: vec![],
		linear_results: vec![],
		order: None,
		span: None,
	});
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())?;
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
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())
}

#[gtest]
fn budget_covers_the_inline_body_its_binding_block_and_verifier_scratch() -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let mut program = with_bindings()?;
	program
		.blocks
		.first_mut()
		.or_fail()?
		.linear_outputs
		.reserve(512);
	let limits = CompileLimits {
		// One routine, two blocks, two formals. Two instructions produce
		// two scalars, with one memory argument, four linear definitions
		// and one phase contribution.
		blocks: 2,
		slots: 2,
		nodes: 11,
		qubits: 1,
		storage_bytes: program.retained_bytes()?,
		..CompileLimits::default()
	};
	let Err(error) = control_flow::<RoutineId>(&program, limits) else {
		return fail!("verifier scratch was free");
	};
	let usage = error.resource.or_fail()?;
	verify_eq!(usage.resource, ResourceKind::StorageBytes)?;
	let bytes = usize::try_from(usage.requested)?;
	let exact = CompileLimits {
		storage_bytes: bytes,
		..limits
	};
	control_flow::<RoutineId>(&program, exact)?;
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
		let Err(error) = control_flow::<RoutineId>(&program, short) else {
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
				repeat: RepeatCount::ONE.checked_mul(1_000_000)?,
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
fn inactive_calls_require_ordered_references_owned_destinations_and_positional_returns()
-> Result<()> {
	let original = mixed_calls()?;
	let limits = CompileLimits::default();
	control_flow::<RoutineId>(&original, limits)?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let call = block.instructions.last_mut().or_fail()?;
	*block.linear_outputs.last_mut().or_fail()? = call.order.take().or_fail()?.input;
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let [target, control, _] = block.linear_outputs.as_mut_slice() else {
		return fail!("missing caller output");
	};
	std::mem::swap(target, control);
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())?;

	let mut broken = original.clone();
	let block = broken.blocks.first_mut().or_fail()?;
	let K::Call { region, .. } = &mut block.instructions.get_mut(1).or_fail()?.kind else {
		return fail!("missing coherent call");
	};
	*region = coherent_root()?.entry;
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())?;

	let mut broken = original;
	let block = broken.blocks.first_mut().or_fail()?;
	let K::Call { modifiers, .. } = &mut block.instructions.last_mut().or_fail()?.kind else {
		return fail!("missing effectful call");
	};
	modifiers.adjoint = true;
	verify_true!(control_flow::<RoutineId>(&broken, limits).is_err())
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
	modifiers.repeat = zero;
	control_flow::<RoutineId>(&program, limits)?;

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
	verify_true!(control_flow::<RoutineId>(&program, limits).is_err())?;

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
	modifiers.repeat = RepeatCount::ONE.checked_mul(3)?;
	control_flow::<RoutineId>(&program, limits)?;
	Ok(())
}
