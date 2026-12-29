//! Observe linking through fresh verified publications and their callers.
use super::{
	Routine, Unitary,
	link::{Import, link},
};
use crate::{
	Angle, Effectful, SourceId, SourceSpan,
	classical::{FloatWidth, ScalarType, ScalarValue},
	quantum::ControlState,
	semantic::CompileLimits,
	ssa::{
		self, Block, CallModifiers, Captures, CoherentBody, CoherentInstruction, CoherentOperation,
		Instruction, InstructionKind as K, Interface, LinearType, Order, PhaseTerm, RepeatCount,
		RoutineAngle, RoutineBinding, RoutineBody, RoutineKind, RoutineProgram, Slot, Terminator,
		Type,
	},
};
use googletest::prelude::*;

fn calls(edges: &[&[usize]]) -> Result<RoutineProgram> {
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(edges.len(), 0, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	for (index, children) in edges.iter().enumerate() {
		let order = values.allocate_linear(LinearType::Order)?;
		let instructions = children
			.iter()
			.map(|&child| CoherentInstruction {
				operation: CoherentOperation::Call(RoutineBinding {
					routine: program.routine_id(child),
					wires: vec![],
					angles: vec![],
				}),
				modifiers: CallModifiers::default(),
				linear_operands: vec![],
				linear_results: vec![],
				span: None,
			})
			.collect();
		program.routines.push(ssa::Routine {
			id: program.routine_id(index),
			name: String::new(),
			parameters: vec![],
			result: Type::Void,
			kind: RoutineKind::Unitary,
			body: RoutineBody::Coherent(CoherentBody {
				linear_outputs: vec![order.id],
				linear_arguments: vec![order],
				instructions,
				..Default::default()
			}),
		});
	}
	Ok(program)
}

#[gtest]
fn a_diamond_and_another_import_of_its_leaf_fit_once_without_unrelated_definitions() -> Result<()> {
	let source = calls(&[&[1, 2], &[3], &[3], &[], &[]])?.verify(CompileLimits::default())?;
	let diamond = Routine::<Unitary>::from_verified(&source, source.program().entry)?;
	let leaf = Routine::<Unitary>::from_verified(&source, source.program().routine_id(3))?;
	let caller = calls(&[&[5, 7]])?;
	let imports = [
		Import::new(caller.routine_id(5), &diamond),
		Import::new(caller.routine_id(7), &leaf),
	];
	let limits = CompileLimits {
		blocks: 5,
		..Default::default()
	};
	let linked = link(&caller, &Captures::default(), &imports, limits)?
		.verified()
		.clone();
	expect_ne!(linked.snapshot(), source.snapshot());
	expect_eq!(linked.call_frames(linked.program().entry), Some(4));
	expect_that!(
		link(
			&caller,
			&Captures::default(),
			&imports,
			CompileLimits {
				blocks: 4,
				..limits
			}
		),
		err(anything())
	);
	Ok(())
}
fn scalar_and_wires(program: &mut RoutineProgram, scalar: bool, width: usize) -> Result<()> {
	let mut values = program.value_allocator(CompileLimits::default())?;
	let row = program.routines.first_mut().or_fail()?;
	let RoutineBody::Coherent(body) = &mut row.body else {
		return fail!("coherent definition required");
	};
	for wire in
		std::iter::repeat_n(false, usize::from(scalar)).chain(std::iter::repeat_n(true, width))
	{
		let id = ssa::SlotId::new(program.id, program.slots.len());
		program.slots.push(Slot {
			id,
			region: program.entry,
			name: String::new(),
			ty: if wire {
				Type::Qubit(1)
			} else {
				Type::Scalar(ScalarType::Float(FloatWidth::F64))
			},
			mutable: wire,
			reference: wire,
			interface: Interface::Parameter,
		});
		row.parameters.push(id);
		if wire {
			let input = values.allocate_linear(LinearType::Qubit)?;
			body.linear_outputs.insert(0, input.id);
			body.linear_arguments.insert(0, input);
		}
	}
	Ok(())
}

#[gtest]
fn separate_bindings_preserve_cancelled_phase_leaves_and_caller_checks() -> Result<()> {
	let limits = CompileLimits::default();
	let mut leaf = calls(&[&[]])?;
	scalar_and_wires(&mut leaf, true, 0)?;
	let theta = Angle::parameter(leaf.angle_parameter(leaf.slot_id(0))?)?;
	let term = theta.added(&theta.negated()?)?.added(&Angle::pi(1, 4)?)?;
	let RoutineBody::Coherent(body) = &mut leaf.routines.first_mut().or_fail()?.body else {
		return fail!("expected phase");
	};
	body.phase.push(PhaseTerm {
		before_instruction: 0,
		angle: RoutineAngle::Expression(term),
		adjoint: false,
		repeat: RepeatCount::ONE,
		span: None,
	});
	let source = leaf.verify(limits)?;
	let child = Routine::<Unitary>::from_verified(&source, source.program().entry)?;
	let mut caller = calls(&[&[1, 1]])?;
	scalar_and_wires(&mut caller, false, 2)?;
	let imports = [Import::new(caller.routine_id(1), &child)];
	let mut values = caller.value_allocator(limits)?;
	let RoutineBody::Coherent(body) = &mut caller.routines.first_mut().or_fail()?.body else {
		return fail!("expected caller");
	};
	for (index, ((sign, radians), item)) in [(ControlState::Zero, -0.0), (ControlState::One, 1.25)]
		.into_iter()
		.zip(&mut body.instructions)
		.enumerate()
	{
		item.modifiers = CallModifiers {
			controls: vec![sign],
			..Default::default()
		};
		let wire = body.linear_outputs.get_mut(index).or_fail()?;
		let result = values.allocate_linear(LinearType::Qubit)?;
		item.linear_operands.push(*wire);
		*wire = result.id;
		item.linear_results.push(result);
		let CoherentOperation::Call(binding) = &mut item.operation else {
			return fail!("expected call");
		};
		binding.angles.push(RoutineAngle::Bound {
			radians,
			target: None,
		});
	}
	let linked = link(
		&caller,
		&Captures::default(),
		&imports,
		CompileLimits {
			blocks: 2,
			..limits
		},
	)?
	.verified()
	.clone();
	let program = linked.program();
	let (row, phase) = program
		.routines
		.iter()
		.find_map(|row| {
			let RoutineBody::Coherent(body) = &row.body else {
				return None;
			};
			Some((row, &body.phase.first()?.angle))
		})
		.or_fail()?;
	let RoutineAngle::Expression(angle) = phase else {
		return fail!("expected exact phase");
	};
	let formal = program.angle_parameter(*row.parameters.first().or_fail()?)?;
	expect_ne!(
		formal,
		source
			.program()
			.angle_parameter(source.program().slot_id(0))?
	);
	expect_eq!(angle.parameters()?, vec![formal]);
	expect_eq!(
		angle.evaluate(&std::collections::BTreeMap::from([(formal, 1.25)]))?,
		std::f64::consts::FRAC_PI_4
	);
	let RoutineBody::Coherent(body) = &mut caller.routines.first_mut().or_fail()?.body else {
		return fail!("expected caller");
	};
	let CoherentOperation::Call(binding) = &mut body.instructions.last_mut().or_fail()?.operation
	else {
		return fail!("expected call");
	};
	binding.angles.clear();
	expect_that!(
		link(&caller, &Captures::default(), &imports, limits),
		err(anything())
	);
	Ok(())
}

fn procedures(children: &[usize], definition: bool) -> Result<RoutineProgram> {
	let limits = CompileLimits::default();
	let count = if definition { 2 } else { 1 };
	let mut program = RoutineProgram::with_capacity(count, count, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	let ty = Type::Scalar(ScalarType::Float(FloatWidth::F64));
	for index in 0..count {
		let region = program.routine_id(index);
		let entry = program.block_id(index);
		let memory = values.allocate(Type::Memory)?;
		let order = values.allocate_linear(LinearType::Order)?;
		let mut input = order.id;
		let mut instructions = Vec::new();
		let mut returned = None;
		let kinds = if index == 0 {
			children
				.iter()
				.map(|&child| K::Call {
					region: program.routine_id(child),
					arguments: vec![],
					modifiers: CallModifiers::default(),
					memory: None,
				})
				.collect()
		} else {
			vec![K::Capture {
				index: 0,
				ty: ty.clone(),
			}]
		};
		for kind in kinds {
			let value = values.allocate(ty.clone())?;
			returned = Some(value.id);
			let output = values.allocate_linear(LinearType::Order)?.id;
			instructions.push(Instruction {
				kind,
				results: vec![value],
				linear_operands: vec![],
				linear_results: vec![],
				order: Some(Order { input, output }),
				span: Some(SourceSpan::location(SourceId::new(2), 1..2)?),
			});
			input = output;
		}
		let (result, term) = if index == 0 {
			(Type::Void, Terminator::End { memory: memory.id })
		} else {
			(
				ty.clone(),
				Terminator::Return {
					value: returned,
					memory: memory.id,
				},
			)
		};
		program.routines.push(ssa::Routine {
			id: region,
			name: String::new(),
			kind: RoutineKind::Effectful,
			parameters: vec![],
			result,
			body: RoutineBody::ControlFlow { entry },
		});
		program.blocks.push(Block {
			id: entry,
			region,
			arguments: vec![memory],
			linear_arguments: vec![order],
			linear_outputs: vec![input],
			instructions,
			terminator: Some(term),
			predecessors: vec![],
			sealed: true,
		});
	}
	Ok(program)
}

fn radians(angle: Angle) -> Result<Captures> {
	let actual = angle.evaluate(&std::collections::BTreeMap::new())?;
	Ok(Captures {
		scalars: vec![ScalarValue::floating(FloatWidth::F64, actual)?].into(),
		exact: std::collections::BTreeMap::from([(0, angle)]).into(),
		..Default::default()
	})
}

#[gtest]
fn procedure_publications_keep_their_values_sources_and_last_invocations() -> Result<()> {
	let limits = CompileLimits::default();
	let template = procedures(&[1], true)?;
	let first = template
		.clone()
		.verify_with_captures(radians(Angle::pi(1, 2)?)?, limits)?;
	let second = template
		.clone()
		.verify_with_captures(radians(Angle::radians(-0.0)?)?, limits)?;
	let a = Routine::<Effectful>::from_verified(&first, template.routine_id(1))?.repeat(3)?;
	let b = Routine::<Effectful>::from_verified(&second, template.routine_id(1))?;
	let caller = procedures(&[5, 6], false)?;
	let imports = [
		Import::new(caller.routine_id(5), &a),
		Import::new(caller.routine_id(6), &b),
	];
	let publication = link(&caller, &Captures::default(), &imports, limits)?;
	let linked = publication.verified();
	let main = linked
		.program()
		.blocks
		.iter()
		.find(|block| block.region == linked.program().entry)
		.or_fail()?;
	let mut sources = std::collections::BTreeSet::new();
	for (((item, count), actual), snapshot) in main
		.instructions
		.iter()
		.zip([3, 1])
		.zip([std::f64::consts::FRAC_PI_2, -0.0])
		.zip([first.snapshot(), second.snapshot()])
	{
		let result = item.results.first().or_fail()?;
		expect_eq!(linked.last_invocation(result.id).or_fail()?.get(), count);
		let K::Call { region, .. } = item.kind else {
			return fail!("expected a procedure call");
		};
		let body = linked
			.program()
			.blocks
			.iter()
			.find(|block| block.region == region)
			.or_fail()?;
		let value = body.instructions.first().or_fail()?;
		let K::Capture { index, .. } = value.kind else {
			return fail!("expected a captured value");
		};
		expect_eq!(
			linked
				.captures()
				.scalars
				.get(index)
				.or_fail()?
				.to_f64()?
				.to_bits(),
			actual.to_bits()
		);
		expect_eq!(
			linked
				.captures()
				.exact
				.get(&index)
				.or_fail()?
				.evaluate(&std::collections::BTreeMap::new())?
				.to_bits(),
			actual.to_bits()
		);
		let span = value.span.or_fail()?;
		expect_eq!(span.range(), 1..2);
		expect_eq!(
			publication.source_origin(span.source()),
			Some((Some(snapshot), SourceId::new(2)))
		);
		expect_ne!(span.source(), item.span.or_fail()?.source());
		expect_true!(sources.insert(span.source()));
	}
	Ok(())
}

pub(super) fn single_wire(children: &[usize]) -> Result<RoutineProgram> {
	let mut caller = calls(&[children])?;
	scalar_and_wires(&mut caller, false, 1)?;
	let mut values = caller.value_allocator(CompileLimits::default())?;
	let row = caller.routines.first_mut().or_fail()?;
	row.kind = RoutineKind::Numerical;
	let RoutineBody::Coherent(body) = &mut row.body else {
		return Err(crate::semantic::SemanticError::invalid("missing caller").into());
	};
	for item in &mut body.instructions {
		let wire = body.linear_outputs.first_mut().or_fail()?;
		let next = values.allocate_linear(LinearType::Qubit)?;
		item.linear_operands = vec![*wire];
		*wire = next.id;
		item.linear_results = vec![next];
		let CoherentOperation::Call(binding) = &mut item.operation else {
			return Err(crate::semantic::SemanticError::invalid("expected a call").into());
		};
		binding.wires = vec![0];
	}
	Ok(caller)
}

#[gtest]
fn linked_branches_keep_the_same_finite_leaf_and_both_kinds_of_matrix_evidence() -> Result<()> {
	use crate::{MatrixPolicy, Numerical, NumericalOperator, quantum::QuantumRegionBuilder};
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let matrix = NumericalOperator::from_fn(2, policy, |i, j| {
		num_complex::Complex64::from(f64::from(i != j))
	})?;
	let native = matrix.clone().admit_unitary(0.0, policy, 28)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(crate::quantum::Gate::H, &[q], &[])?;
	let first = builder.numerical(matrix.clone(), &[q], &[])?;
	let second = builder.numerical(native.clone(), &[q], &[])?;
	let leaf = Routine::<Numerical>::from_region(&builder.finish()?, -0.0, policy, limits)?;
	let branch = single_wire(&[2])?;
	let bind = || -> Result<Routine<Numerical>> {
		let linked = link(
			&branch,
			&Captures::default(),
			&[Import::new(branch.routine_id(2), &leaf)],
			limits,
		)?;
		Ok(linked.routine::<Numerical>(linked.verified().program().entry)?)
	};
	let (left, right) = (bind()?, bind()?);
	let caller = single_wire(&[1, 2])?;
	let imports = [
		Import::new(caller.routine_id(1), &left),
		Import::new(caller.routine_id(2), &right),
	];
	let linked = link(
		&caller,
		&Captures::default(),
		&imports,
		CompileLimits {
			blocks: 4,
			..limits
		},
	)?;
	expect_eq!(linked.verified().reachable_matrices().count(), 2);
	let child = linked
		.verified()
		.program()
		.routines
		.iter()
		.find_map(|row| {
			linked
				.routine::<Numerical>(row.id)
				.ok()
				.filter(|r| r.finite_history().is_some())
		})
		.or_fail()?;
	let (raw, checked) = child.finite_matrix(first).or_fail()?;
	let (admitted, _) = child.finite_matrix(second).or_fail()?;
	expect_eq!(raw.storage(), matrix.storage());
	expect_eq!(raw.storage(), admitted.storage());
	expect_true!(raw.unitary_evidence().is_none());
	expect_eq!(admitted.evidence_identity(), native.evidence_identity());
	expect_eq!(checked.tolerance.to_bits(), (-0.0_f64).to_bits());
	Ok(())
}

#[gtest]
fn modified_imports_preserve_the_interface_and_cannot_strengthen_the_kind() -> Result<()> {
	let limits = CompileLimits::default();
	let owner = calls(&[&[]])?.verify(limits)?;
	let original = Routine::<Unitary>::from_verified(&owner, owner.program().entry)?;
	let view = original
		.controlled(&[ControlState::Zero], limits)?
		.adjoint()
		.repeat(1_000_000)?;
	let one = single_wire(&[1])?;
	let import = Import::new(one.routine_id(1), &view);
	let linked = link(&one, &Captures::default(), &[import], limits)?;
	expect_eq!(
		linked
			.verified()
			.call_frames(linked.verified().program().entry),
		Some(3)
	);
	let wrong = calls(&[&[1]])?;
	expect_true!(
		link(
			&wrong,
			&Captures::default(),
			&[Import::new(wrong.routine_id(1), &view)],
			limits
		)
		.is_err()
	);
	let weakened: Routine<crate::Numerical> = original.into();
	expect_true!(
		link(
			&wrong,
			&Captures::default(),
			&[Import::new(wrong.routine_id(1), &weakened)],
			limits
		)
		.is_err()
	);
	Ok(())
}

#[gtest]
fn import_work_is_bounded_even_for_repeated_declarations_of_one_definition() -> Result<()> {
	let limits = CompileLimits::default();
	let owner = calls(&[&[]])?.verify(limits)?;
	let child = Routine::<Unitary>::from_verified(&owner, owner.program().entry)?;
	let caller = calls(&[&[1]])?;
	let declarations = (1..=64)
		.map(|index| Import::new(caller.routine_id(index), &child))
		.collect::<Vec<_>>();
	let link_at = |limits| link(&caller, &Captures::default(), &declarations, limits);
	let error = link_at(CompileLimits {
		nodes: 32,
		..limits
	})
	.err()
	.or_fail()?;
	expect_eq!(
		error.resource.or_fail()?.resource,
		crate::diagnostic::ResourceKind::CompileNodes
	);
	// Find the exact supported limit without encoding allocation layouts.
	for work in [true, false] {
		let mut low = 0usize;
		let mut high = if work {
			limits.nodes
		} else {
			limits.storage_bytes
		};
		let run = |n| {
			link_at(if work {
				CompileLimits { nodes: n, ..limits }
			} else {
				CompileLimits {
					storage_bytes: n,
					..limits
				}
			})
		};
		run(high)?;
		while low.checked_add(1).or_fail()? < high {
			let middle = usize::midpoint(low, high);
			if run(middle).is_ok() {
				high = middle;
			} else {
				low = middle;
			}
		}
		let first = run(high)?;
		let short = run(low).err().or_fail()?;
		expect_eq!(short.kind, crate::semantic::ErrorKind::Resource);
		expect_ne!(
			run(high)?.verified().snapshot(),
			first.verified().snapshot()
		);
	}
	Ok(())
}

#[gtest]
fn a_failed_binding_reports_the_template_site_and_leaves_both_publications_independent()
-> Result<()> {
	let limits = CompileLimits::default();
	let template = procedures(&[1], true)?;
	let first = link(&template, &radians(Angle::pi(1, 2)?)?, &[], limits)?;
	let invalid = Captures {
		scalars: vec![ScalarValue::boolean(true)].into(),
		..Default::default()
	};
	let error = link(&template, &invalid, &[], limits).err().or_fail()?;
	expect_eq!(
		error.span,
		Some(SourceSpan::location(SourceId::new(2), 1..2)?)
	);
	let second = link(&template, &radians(Angle::radians(-0.0)?)?, &[], limits)?;
	expect_ne!(first.verified().snapshot(), second.verified().snapshot());
	for (linked, expected) in [(first, std::f64::consts::FRAC_PI_2), (second, -0.0)] {
		expect_eq!(
			linked
				.verified()
				.captures()
				.scalars
				.first()
				.or_fail()?
				.to_f64()?
				.to_bits(),
			expected.to_bits()
		);
	}
	Ok(())
}

#[gtest]
fn checked_handles_extracted_with_or_without_history_still_refer_to_one_entry() -> Result<()> {
	let limits = CompileLimits::default();
	let owner = calls(&[&[]])?.verify(limits)?;
	let original = Routine::<Unitary>::from_verified(&owner, owner.program().entry)?;
	let branch = calls(&[&[3]])?;
	let intermediate = link(
		&branch,
		&Captures::default(),
		&[Import::new(branch.routine_id(3), &original)],
		limits,
	)?;
	let program = intermediate.verified().program();
	let leaf = program
		.routines
		.iter()
		.find(|r| r.id != program.entry)
		.or_fail()?
		.id;
	let plain = Routine::<Unitary>::from_verified(intermediate.verified(), leaf)?;
	let linked = intermediate.routine::<Unitary>(leaf)?;
	expect_true!(plain.same_entry(&linked));
	let caller = calls(&[&[1, 2, 3]])?;
	let imports = [
		Import::new(caller.routine_id(1), &plain),
		Import::new(caller.routine_id(2), &linked),
		Import::new(caller.routine_id(3), &original),
	];
	link(
		&caller,
		&Captures::default(),
		&imports,
		CompileLimits {
			blocks: 2,
			..limits
		},
	)?;
	Ok(())
}

#[gtest]
fn foreign_operands_are_reported_at_the_original_call_before_renaming() -> Result<()> {
	let limits = CompileLimits::default();
	let source = single_wire(&[])?.verify(limits)?;
	let child = Routine::<crate::Numerical>::from_verified(&source, source.program().entry)?;
	let mut caller = single_wire(&[7])?;
	let local = caller.routine_id(7);
	let imports = [Import::new(local, &child)];
	let bind = |caller: &RoutineProgram, imports: &[Import<'_>]| {
		link(caller, &Captures::default(), imports, limits)
	};
	expect_true!(bind(&caller, &[]).is_err());
	expect_true!(
		bind(
			&caller,
			&[Import::new(source.program().routine_id(7), &child)]
		)
		.is_err()
	);
	expect_true!(
		bind(
			&caller,
			&[Import::new(local, &child), Import::new(local, &child)]
		)
		.is_err()
	);
	bind(&caller, &imports)?;
	let RoutineBody::Coherent(body) = &mut caller.routines.first_mut().or_fail()?.body else {
		return fail!("expected caller");
	};
	let item = body.instructions.first_mut().or_fail()?;
	let site = SourceSpan::location(SourceId::new(99), 7..9)?;
	item.span = Some(site);
	let RoutineBody::Coherent(input) = &source.program().routines.first().or_fail()?.body else {
		return fail!("expected child");
	};
	*item.linear_operands.first_mut().or_fail()? = input.linear_arguments.first().or_fail()?.id;
	let failure = bind(&caller, &imports).err().or_fail()?;
	expect_eq!(failure.kind, crate::semantic::ErrorKind::InvalidIr);
	expect_eq!(failure.span, Some(site));
	Ok(())
}

fn program_with_loops() -> Result<RoutineProgram> {
	use crate::{
		classical::Width,
		ssa::{
			PowerFactor::{Known, Value},
			Repetition,
		},
	};
	let limits = CompileLimits::default();
	let mut program = procedures(&[1], true)?;
	let mut values = program.value_allocator(limits)?;
	let callee = program.routine_id(2);
	let order = values.allocate_linear(LinearType::Order)?;
	program.routines.push(ssa::Routine {
		id: callee,
		parameters: vec![],
		name: String::new(),
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			..Default::default()
		}),
	});
	let block = program.blocks.last_mut().or_fail()?;
	let phase = block
		.instructions
		.first()
		.or_fail()?
		.results
		.first()
		.or_fail()?
		.id;
	let count = ScalarValue::signed(Width::new(32)?, -2)?;
	let factor = values.allocate(Type::Scalar(count.ty()))?;
	let modifiers = CallModifiers {
		repeat: Repetition::Loop(vec![Known(3), Value(factor.id), Known(0), Value(factor.id)]),
		..Default::default()
	};
	for (kind, results) in [
		(K::Constant(count), vec![factor]),
		(
			K::Gate {
				gate: crate::GateKind::GlobalPhase,
				arguments: vec![phase],
				modifiers: modifiers.clone(),
			},
			vec![],
		),
		(
			K::Call {
				region: callee,
				arguments: vec![],
				memory: None,
				modifiers,
			},
			vec![],
		),
	] {
		block.instructions.push(Instruction {
			kind,
			results,
			linear_operands: vec![],
			linear_results: vec![],
			order: None,
			span: None,
		});
	}
	Ok(program)
}

#[gtest]
fn nested_builtin_and_call_loops_keep_ordered_factor_uses_after_linking() -> Result<()> {
	use crate::ssa::{
		PowerFactor::{Known, Value},
		Repetition,
	};
	let limits = CompileLimits::default();
	let source = program_with_loops()?.verify_with_captures(radians(Angle::pi(1, 2)?)?, limits)?;
	let handle = Routine::<Effectful>::from_verified(&source, source.program().routine_id(1))?;
	let caller = procedures(&[1], false)?;
	let linked = link(
		&caller,
		&Captures::default(),
		&[Import::new(caller.routine_id(1), &handle)],
		limits,
	)?;
	let publication = linked.verified();
	expect_eq!(
		publication.call_frames(publication.program().entry),
		Some(3)
	);
	let mut checked = 0usize;
	for item in publication
		.program()
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
	{
		if let K::Call { modifiers, .. } | K::Gate { modifiers, .. } = &item.kind
			&& let Repetition::Loop(factors) = &modifiers.repeat
		{
			let [Known(3), Value(first), Known(0), Value(second)] = factors.as_slice() else {
				return fail!("power factors changed order");
			};
			expect_eq!(first, second);
			expect_eq!(first.owner(), publication.program().id);
			checked = checked.checked_add(1).or_fail()?;
		}
	}
	expect_eq!(checked, 2);
	Ok(())
}

mod prune;
