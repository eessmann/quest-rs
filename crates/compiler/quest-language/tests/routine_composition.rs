//! Typed composition through the public construction and verification boundaries.
use googletest::prelude::*;
use quest_language::{
	Angle, Numerical, Routine, Unitary,
	quantum::{Gate, QuantumRegionBuilder},
	semantic::CompileLimits,
};

fn rotation(width: usize) -> Result<Routine<Unitary>> {
	let mut builder = QuantumRegionBuilder::new(width, 0)?;
	let theta = Angle::parameter(builder.parameter("theta")?)?;
	builder.gate(Gate::Ry(theta.clone()), &[builder.qubit(0)?], &[])?;
	builder.global_phase(theta, &[])?;
	Ok(Routine::<Unitary>::from_region(
		&builder.finish()?,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn conjugation_has_the_middle_kind_and_preserves_the_common_interface() -> Result<()> {
	let limits = CompileLimits::default();
	let outside = rotation(2)?.pow(-1_000)?.repeat(1_000)?;
	let middle: Routine<Numerical> = outside.adjoint().into();
	let combined: Routine<Numerical> = middle.conjugated_by(&outside, limits)?;
	expect_eq!(combined.num_angles(), 1);
	expect_eq!(combined.num_qubits(), 2);
	expect_eq!(combined.repetitions(), 1);
	expect_false!(combined.is_adjoint());
	expect_false!(combined.same_entry(&outside));
	expect_true!(combined.same_entry(&combined.adjoint()));
	expect_true!(outside.is_adjoint());
	expect_eq!(outside.repetitions(), 1_000_000);
	Ok(())
}

#[gtest]
fn select_adds_the_final_wire_and_preserves_the_weaker_arm_in_either_position() -> Result<()> {
	use quest_language::quantum::ControlState::{One, Zero};
	let limits = CompileLimits::default();
	let zero = rotation(1)?
		.controlled(&[One], limits)?
		.controlled(&[Zero], limits)?;
	let one = zero.inverse().repeat(3)?;
	let exact: Routine<Unitary> = zero.select(&one, limits)?;
	let weaker: Routine<Numerical> = one.into();
	let left: Routine<Numerical> = weaker.select(&zero, limits)?;
	let right: Routine<Numerical> = zero.select(&weaker, limits)?;
	let both: Routine<Numerical> = weaker.select(&weaker, limits)?;
	expect_eq!(exact.num_qubits(), 4);
	expect_eq!(left.num_angles(), 1);
	expect_eq!(right.num_qubits(), 4);
	expect_eq!(both.num_qubits(), 4);
	expect_false!(both.same_entry(&weaker));
	expect_eq!(zero.controls(), &[Zero, One]);
	expect_eq!(exact.controls(), &[]);
	let view = exact.controlled(&[One, Zero], limits)?.pow(-2)?.repeat(3)?;
	expect_eq!(view.controls(), &[One, Zero]);
	expect_eq!(view.num_qubits(), 6);
	expect_true!(view.is_adjoint());
	expect_eq!(view.repetitions(), 6);
	expect_true!(view.repeat(usize::MAX).is_err());
	expect_true!(view.same_entry(&exact));
	Ok(())
}

#[gtest]
fn incompatible_interfaces_are_type_errors_even_for_unused_children() -> Result<()> {
	use quest_language::semantic::ErrorKind;
	let limits = CompileLimits::default();
	let a = rotation(1)?.repeat(0)?;
	let fixed = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let b = Routine::<Unitary>::from_region(&fixed, limits)?;
	let c = rotation(2)?;
	for other in [b, c] {
		for attempt in [
			a.select(&other, limits),
			other.select(&a, limits),
			a.conjugated_by(&other, limits),
			other.conjugated_by(&a, limits),
		] {
			expect_eq!(attempt.err().or_fail()?.kind, ErrorKind::Type);
		}
	}
	expect_eq!(a.repetitions(), 0);
	expect_eq!(a.select(&a, limits)?.num_qubits(), 2);
	Ok(())
}

#[gtest]
fn select_pairs_angle_and_wire_positions_independently_of_declaration_order() -> Result<()> {
	use quest_language::{
		classical::{FloatWidth, ScalarType},
		ssa::{
			self, CoherentBody, Interface, LinearType, RoutineBody, RoutineKind, RoutineProgram,
			Slot, Type,
		},
	};
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 0, 2, limits)?;
	let mut values = program.value_allocator(limits)?;
	let qubit = values.allocate_linear(LinearType::Qubit)?;
	let token = values.allocate_linear(LinearType::Order)?;
	for ty in [
		Type::Qubit(1),
		Type::Scalar(ScalarType::Float(FloatWidth::F64)),
	] {
		let wire = matches!(ty, Type::Qubit(_));
		program.slots.push(Slot {
			id: program.slot_id(program.slots.len()),
			region: program.entry,
			name: String::new(),
			ty,
			mutable: wire,
			reference: wire,
			interface: Interface::Parameter,
		});
	}
	program.routines.push(ssa::Routine {
		id: program.entry,
		name: String::new(),
		parameters: vec![program.slot_id(0), program.slot_id(1)],
		kind: RoutineKind::Unitary,
		result: Type::Void,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: vec![qubit.id, token.id],
			linear_arguments: vec![qubit, token],
			..Default::default()
		}),
	});
	let verified = program.verify(limits)?;
	let wire_first = Routine::<Unitary>::from_verified(&verified, verified.program().entry)?;
	let shared = wire_first.select(
		&wire_first,
		CompileLimits {
			blocks: 2,
			..limits
		},
	)?;
	expect_eq!(shared.num_qubits(), 2);
	let angle_first = rotation(1)?;
	let combined = wire_first.select(&angle_first, limits)?;
	expect_eq!(combined.num_angles(), 1);
	expect_eq!(combined.num_qubits(), 2);
	Ok(())
}

#[gtest]
fn insufficient_work_is_rejected_before_allocating_the_interface() -> Result<()> {
	let left = rotation(128)?;
	let right = left.inverse();
	let limits = CompileLimits {
		nodes: 1,
		..Default::default()
	};
	let mut outcome = None;
	let allocation = allocation_counter::measure(|| {
		outcome = Some(left.select(&right, limits));
	});
	let error = outcome.or_fail()?.err().or_fail()?;
	expect_eq!(error.kind, quest_language::semantic::ErrorKind::Resource);
	// Allow the diagnostic but no vector proportional to the input width.
	expect_lt!(
		allocation.bytes_max,
		u64::try_from(size_of::<[usize; 128]>())?
	);
	expect_eq!(
		left.select(&right, CompileLimits::default())?.num_qubits(),
		129
	);
	Ok(())
}

#[gtest]
fn a_diamond_shares_only_the_original_definition_and_survives_failed_links() -> Result<()> {
	let limits = CompileLimits::default();
	let leaf = rotation(1)?;
	let branch = |gate: &Routine<Unitary>| gate.conjugated_by(gate, limits);
	let left = branch(&leaf)?;
	let right = branch(&leaf)?;
	let distinct = branch(&rotation(1)?)?;
	expect_false!(left.same_entry(&right));
	// The select, two independently composed conjugations and their common leaf.
	let exact = CompileLimits {
		blocks: 4,
		call_depth: 3,
		..limits
	};
	expect_true!(left.select(&distinct, exact).is_err());
	for short in [
		CompileLimits { blocks: 3, ..exact },
		CompileLimits {
			call_depth: 2,
			..exact
		},
		CompileLimits { slots: 2, ..exact },
		CompileLimits { qubits: 1, ..exact },
		CompileLimits {
			storage_bytes: 1,
			..exact
		},
	] {
		expect_eq!(
			left.select(&right, short).err().or_fail()?.kind,
			quest_language::semantic::ErrorKind::Resource
		);
	}
	let combined = left.select(&right, exact)?;
	expect_eq!(combined.num_qubits(), 2);
	expect_eq!(combined.num_angles(), 1);
	expect_false!(combined.same_entry(&left.select(&right, exact)?));
	Ok(())
}
