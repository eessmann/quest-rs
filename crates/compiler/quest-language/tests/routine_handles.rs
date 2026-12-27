//! Public construction, identity and capability contracts.
use googletest::prelude::*;
use quest_language::{
	Effectful, Numerical, Routine, Unitary,
	semantic::CompileLimits,
	ssa::{self, CoherentBody, LinearType, RoutineBody, RoutineKind, RoutineProgram, Type},
};

fn definitions() -> Result<RoutineProgram> {
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(2, 0, 0, limits)?;
	let mut values = program.value_allocator(limits)?;
	for index in 0..2 {
		let token = values.allocate_linear(LinearType::Order)?;
		program.routines.push(ssa::Routine {
			id: program.routine_id(index),
			name: "empty".into(),
			parameters: vec![],
			result: Type::Void,
			kind: RoutineKind::Unitary,
			body: RoutineBody::Coherent(CoherentBody {
				linear_outputs: vec![token.id],
				linear_arguments: vec![token],
				..CoherentBody::default()
			}),
		});
	}
	Ok(program)
}

#[gtest]
fn only_the_same_entry_of_one_checked_snapshot_is_the_same_routine() -> Result<()> {
	let limits = CompileLimits::default();
	let candidate = definitions()?;
	let first = candidate.entry;
	let second = candidate.routine_id(1);
	let foreign = definitions()?.entry;
	let a = candidate.clone().verify(limits)?;
	let b = candidate.verify(limits)?;
	let get = Routine::<Unitary>::from_verified;
	let handle = get(&a, first)?;
	expect_true!(handle.same_entry(&handle.clone()));
	let shared = a.clone();
	expect_true!(handle.same_entry(&get(&shared, first)?));
	expect_false!(handle.same_entry(&get(&a, second)?));
	expect_false!(handle.same_entry(&get(&b, first)?));
	expect_that!(get(&a, foreign), err(anything()));
	Ok(())
}

#[gtest]
fn weakening_preserves_identity_and_never_strengthens_a_declared_kind() -> Result<()> {
	let mut candidate = definitions()?;
	let first = candidate.entry;
	let second = candidate.routine_id(1);
	candidate.routines.last_mut().or_fail()?.kind = RoutineKind::Numerical;
	let owner = candidate.verify(CompileLimits::default())?;
	let exact = Routine::<Unitary>::from_verified(&owner, first)?;
	let numerical: Routine<Numerical> = exact.clone().into();
	let general: Routine<Effectful> = numerical.into();
	expect_true!(general.same_entry(&exact));
	let weaker = Routine::<Numerical>::from_verified(&owner, second)?;
	expect_true!(weaker.same_entry(&Routine::<Effectful>::from_verified(&owner, second)?));
	expect_true!(Routine::<Unitary>::from_verified(&owner, second).is_err());
	Ok(())
}

#[gtest]
fn signed_controls_and_a_million_repeats_share_the_original_entry() -> Result<()> {
	use quest_language::quantum::ControlState::{One, Zero};
	let limits = CompileLimits::default();
	let owner = definitions()?.verify(limits)?;
	let gate = Routine::<Unitary>::from_verified(&owner, owner.program().entry)?;
	let view = gate
		.controlled(&[One], limits)?
		.controlled(&[Zero, One], limits)?
		.pow(-1000)?
		.repeat(1000)?;
	expect_true!(view.same_entry(&gate));
	expect_eq!(view.controls(), &[Zero, One, One]);
	expect_eq!(view.num_qubits(), 3);
	expect_eq!(view.repetitions(), 1_000_000);
	expect_true!(view.is_adjoint());
	expect_false!(view.inverse().is_adjoint());
	let numerical: Routine<Numerical> = view.adjoint().into();
	expect_false!(numerical.is_adjoint());
	let weakened: Routine<Effectful> = numerical.adjoint().into();
	expect_true!(weakened.repeat(usize::MAX).is_err());
	expect_eq!(weakened.repeat(0)?.repetitions(), 0);
	expect_true!(
		gate.controlled(
			&[Zero],
			CompileLimits {
				qubits: 0,
				..limits
			}
		)
		.is_err()
	);
	expect_eq!(
		gate.pow(isize::MIN)?.repetitions(),
		isize::MIN.unsigned_abs()
	);
	Ok(())
}

#[gtest]
fn finite_construction_keeps_the_declared_angles_and_explicit_order() -> Result<()> {
	use quest_language::{
		Angle,
		quantum::{Gate, QuantumRegionBuilder, SourceSpan},
	};
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let left = builder.qubit(0)?;
	let right = builder.qubit(1)?;
	let theta = builder.parameter("theta")?;
	let angle = Angle::parameter(theta)?;
	let first = builder.gate(Gate::Ry(angle.clone()), &[left], &[])?;
	let second = builder.global_phase(angle.clone(), &[])?;
	let source = SourceSpan::new("gates", 10, 13)?;
	builder.set_source(Some(source.clone()));
	let third = builder.gate(Gate::Rz(angle.added(&angle.negated()?)?), &[right], &[])?;
	builder.depend(third, first)?;
	builder.barrier(&[])?;
	let region = builder.finish()?;
	let limits = CompileLimits::default();
	let routine = Routine::<Unitary>::from_region(&region, limits)?;
	expect_eq!(routine.num_qubits(), 2);
	expect_eq!(routine.num_angles(), 1);
	let history = routine.finite_history().or_fail()?;
	expect_eq!(history.explicit_edges(), &[(third, first)]);
	expect_eq!(history.source(third), Some(&source));
	expect_that!(
		history.schedule().take(3).collect::<Vec<_>>(),
		elements_are![eq(&second), eq(&third), eq(&first)]
	);
	expect_true!(
		Routine::<Unitary>::from_region(
			&region,
			CompileLimits {
				storage_bytes: 32,
				..limits
			}
		)
		.is_err()
	);
	let mut reset = QuantumRegionBuilder::new(1, 0)?;
	reset.reset(reset.qubit(0)?)?;
	expect_true!(Routine::<Unitary>::from_region(&reset.finish()?, limits).is_err());
	Ok(())
}

#[gtest]
fn per_matrix_admission_preserves_independent_kernel_evidence_and_shared_storage() -> Result<()> {
	use num_complex::Complex64;
	use quest_language::{
		MatrixPolicy, NumericalOperator,
		quantum::{Control, ControlState, QuantumRegionBuilder},
	};
	let policy = MatrixPolicy::default();
	let raw = NumericalOperator::from_fn(2, policy, |i, j| Complex64::from(f64::from(i != j)))?;
	let native = raw.clone().admit_unitary(0.0, policy, 28)?;
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let target = b.qubit(1)?;
	let controls = [Control::new(b.qubit(0)?, ControlState::Zero)];
	let a = b.numerical(raw.clone(), &[target], &controls)?;
	let c = b.numerical(native.clone(), &[target], &controls)?;
	let region = b.finish()?;
	let limits = CompileLimits::default();
	expect_true!(Routine::<Unitary>::from_region(&region, limits).is_err());
	let check = |max_bytes| {
		Routine::<Numerical>::from_region(&region, -0.0, MatrixPolicy { max_bytes }, limits)
	};
	// One padded 2x2 allocation plus one reusable Gram buffer.
	expect_true!(check(255).is_err());
	let handle = check(256)?;
	let (first, admission) = handle.finite_matrix(a).or_fail()?;
	let (second, _) = handle.finite_matrix(c).or_fail()?;
	expect_eq!(first.storage(), second.storage());
	expect_eq!(first.storage(), raw.storage());
	expect_true!(first.unitary_evidence().is_none());
	expect_eq!(second.evidence_identity(), native.evidence_identity());
	expect_eq!(admission.tolerance.to_bits(), (-0.0_f64).to_bits());
	let mut distinct = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..2 {
		let independent =
			NumericalOperator::from_fn(2, policy, |i, j| Complex64::from(f64::from(i != j)))?;
		distinct.numerical(independent, &[distinct.qubit(0)?], &[])?;
	}
	expect_true!(
		Routine::<Numerical>::from_region(
			&distinct.finish()?,
			0.0,
			MatrixPolicy { max_bytes: 256 },
			limits
		)
		.is_err()
	);
	Ok(())
}

#[gtest]
fn a_failed_bound_import_can_be_retried_with_the_same_angles_and_a_looser_tolerance() -> Result<()>
{
	use num_complex::Complex64;
	use quest_language::{
		Angle, MatrixPolicy, NumericalOperator,
		quantum::{Control, ControlState, Gate, QuantumRegionBuilder},
	};
	let policy = MatrixPolicy::default();
	let limits = CompileLimits::default();
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let q = b.qubit(0)?;
	let control = Control::new(b.qubit(1)?, ControlState::Zero);
	let p = b.parameter("theta")?;
	b.global_phase(Angle::pi(1, 7)?, &[])?;
	b.global_phase(Angle::radians(-0.0)?, &[control])?;
	b.gate(Gate::Rz(Angle::parameter(p)?), &[q], &[control])?;
	b.barrier(&[])?;
	let mut ex = QuantumRegionBuilder::new(1, 0)?;
	ex.global_phase(Angle::pi(1, 7)?, &[])?;
	let exact = ex.finish()?.bind(&[])?;
	let unitary = Routine::<Unitary>::from_bound(&exact, limits)?;
	expect_eq!(unitary.num_angles(), 0);
	let near = NumericalOperator::from_fn(2, policy, |i, j| {
		Complex64::from(if i == j { 0.999 } else { 0.0 })
	})?;
	let id = b.numerical(near, &[q], &[])?;
	let region = b.finish()?.bind(&[(p, -0.0)])?;
	expect_true!(Routine::<Unitary>::from_bound(&region, limits).is_err());
	for tolerance in [f64::NAN, -1.0, 0.002] {
		expect_true!(Routine::<Numerical>::from_bound(&region, tolerance, policy, limits).is_err());
	}
	let checked = Routine::<Numerical>::from_bound(&region, 0.003, policy, limits)?;
	let (_, admission) = checked.finite_matrix(id).or_fail()?;
	expect_eq!(admission.tolerance.to_bits(), 0.003_f64.to_bits());
	expect_eq!(checked.num_angles(), 0);
	Ok(())
}

#[gtest]
fn only_a_void_procedure_can_be_skipped_and_the_program_entry_is_not_callable() -> Result<()> {
	use quest_language::classical::{ScalarType, ScalarValue};
	use ssa::{Block, Instruction, InstructionKind, Terminator};
	let limits = CompileLimits::default();
	let mut p = RoutineProgram::with_capacity(3, 3, 0, limits)?;
	let mut values = p.value_allocator(limits)?;
	for index in 0..3 {
		let id = p.routine_id(index);
		let entry = p.block_id(index);
		let memory = values.allocate(Type::Memory)?;
		let order = values.allocate_linear(LinearType::Order)?;
		let mut instructions = vec![];
		let (result, term) = match index {
			0 => (Type::Void, Terminator::End { memory: memory.id }),
			1 => (
				Type::Void,
				Terminator::Return {
					value: None,
					memory: memory.id,
				},
			),
			_ => {
				let ty = Type::Scalar(ScalarType::Bool);
				let result = values.allocate(ty.clone())?;
				let value = Some(result.id);
				instructions.push(Instruction {
					kind: InstructionKind::Constant(ScalarValue::boolean(true)),
					results: vec![result],
					linear_operands: vec![],
					linear_results: vec![],
					order: None,
					span: None,
				});
				(
					ty,
					Terminator::Return {
						value,
						memory: memory.id,
					},
				)
			}
		};
		p.routines.push(ssa::Routine {
			id,
			name: String::new(),
			kind: RoutineKind::Effectful,
			result,
			parameters: vec![],
			body: RoutineBody::ControlFlow { entry },
		});
		p.blocks.push(Block {
			id: entry,
			region: id,
			arguments: vec![memory],
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			instructions,
			terminator: Some(term),
			predecessors: vec![],
			sealed: true,
		});
	}
	let owner = p.verify(limits)?;
	let handle =
		|index| Routine::<Effectful>::from_verified(&owner, owner.program().routine_id(index));
	expect_true!(handle(0).is_err());
	expect_eq!(handle(1)?.repeat(0)?.repetitions(), 0);
	expect_true!(handle(2)?.repeat(0).is_err());
	expect_eq!(handle(2)?.repeat(3)?.repetitions(), 3);
	expect_true!(
		Routine::<Numerical>::from_verified(&owner, owner.program().routine_id(1)).is_err()
	);
	Ok(())
}

#[gtest]
fn adjoint_and_fixed_repeat_allocate_nothing_for_a_large_definition() -> Result<()> {
	use quest_language::quantum::{ControlState, Gate, QuantumRegionBuilder};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..1024 {
		builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	}
	let gate = Routine::<Unitary>::from_region(&builder.finish()?, limits)?
		.controlled(&[ControlState::Zero], limits)?;
	let mut result = None;
	let allocated = allocation_counter::measure(|| {
		result = Some(gate.adjoint().repeat(1_000_000));
	});
	let repeated = result.or_fail()??;
	expect_eq!(allocated.count_total, 0);
	expect_true!(repeated.same_entry(&gate));
	expect_eq!(repeated.repetitions(), 1_000_000);
	Ok(())
}
