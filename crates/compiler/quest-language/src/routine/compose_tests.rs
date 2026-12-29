//! Evaluate a small family of diagonal examples through the verified SSA seam.
use super::{
	Routine, Unitary,
	definition::Definition,
	link::{Import, link},
};
use crate::{
	Angle,
	quantum::{ControlState, QuantumRegionBuilder},
	semantic::{CompileLimits, SemanticError},
	ssa::{
		self, CallModifiers, Captures, CoherentInstruction, CoherentOperation as Op, LinearType,
		RoutineAngle, RoutineBinding, RoutineBody, RoutineId, RoutineKind, RoutineProgram, Type,
	},
};
use googletest::prelude::*;
use std::collections::BTreeMap;

// Only phases and calls on computational basis states. Every operation here
// is diagonal, so no direction can change a bit or reorder the state.
pub(super) fn phase(
	program: &RoutineProgram,
	id: RoutineId,
	bits: &[bool],
	actuals: &[f64],
) -> Result<f64> {
	let row = program.routine(id).or_fail()?;
	let RoutineBody::Coherent(body) = &row.body else {
		return Err(SemanticError::invalid("expected a coherent routine").into());
	};
	let mut bindings = BTreeMap::new();
	let angles = row
		.parameters
		.iter()
		.filter(|slot| matches!(program.slots[slot.index()].ty, Type::Scalar(_)));
	for (&slot, &value) in angles.zip(actuals) {
		bindings.insert(program.angle_parameter(slot)?, value);
	}
	let angle = |argument: &RoutineAngle| -> Result<f64> {
		match argument {
			RoutineAngle::Expression(value) => Ok(value.evaluate(&bindings)?),
			RoutineAngle::Bound { radians, .. } => Ok(*radians),
			RoutineAngle::Value(_) => Err(SemanticError::invalid("unexpected scalar block").into()),
		}
	};
	let mut total = 0.0;
	for term in &body.phase {
		let value = angle(&term.angle)? * f64::from(u32::try_from(term.repeat.get())?);
		total += if term.adjoint { -value } else { value };
	}
	let mut live: BTreeMap<_, _> = body
		.linear_arguments
		.iter()
		.map(|q| q.id)
		.zip(bits.iter().copied())
		.collect();
	for item in &body.instructions {
		let operands: Vec<_> = item.linear_operands.iter().map(|id| live[id]).collect();
		live.extend(
			item.linear_results
				.iter()
				.map(|q| q.id)
				.zip(operands.iter().copied()),
		);
		let signs = &item.modifiers.controls;
		if signs
			.iter()
			.rev()
			.zip(operands.iter().rev())
			.any(|(sign, bit)| (*sign == ControlState::One) != *bit)
		{
			continue;
		}
		let child = |binding: &RoutineBinding| -> Result<f64> {
			let wires: Vec<_> = binding.wires.iter().map(|&i| operands[i]).collect();
			let args = binding
				.angles
				.iter()
				.map(angle)
				.collect::<Result<Vec<_>>>()?;
			phase(program, binding.routine, &wires, &args)
		};
		let value = match &item.operation {
			Op::Call(binding) => child(binding)?,
			Op::Select {
				selector,
				zero,
				one,
			} => child(if operands[*selector] { one } else { zero })?,
			Op::Conjugation { outside, middle } => {
				let v = child(outside)?;
				v + child(middle)? - v
			}
			_ => {
				return Err(
					SemanticError::invalid("expected only phase contributions and calls").into(),
				);
			}
		};
		let repeated = value * f64::from(u32::try_from(item.modifiers.repeat.get())?);
		total += if item.modifiers.adjoint {
			-repeated
		} else {
			repeated
		};
	}
	Ok(total)
}

#[gtest]
fn modified_arms_retain_their_phase_and_control_order_when_linked_again() -> Result<()> {
	use ControlState::{One, Zero};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let a = Angle::parameter(builder.parameter("a")?)?;
	let b = Angle::parameter(builder.parameter("b")?)?;
	builder.global_phase(a.added(&a)?.added(&b)?, &[])?;
	let leaf = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let zero = leaf.controlled(&[Zero, One], limits)?.pow(-2)?;
	let one = leaf.controlled(&[One, Zero], limits)?.repeat(3)?;
	let select = zero.select(&one, limits)?;
	let child = select
		.conjugated_by(&select.inverse(), limits)?
		.controlled(&[One, Zero], limits)?
		.adjoint();

	// An external caller supplies both actuals and uses reversed wire order.
	let Definition {
		mut program,
		mut body,
		mut values,
	} = Definition::new(6, 0, 1, 0, limits)?;
	let import = program.routine_id(1);
	let mut site = CoherentInstruction {
		operation: Op::Call(RoutineBinding {
			routine: import,
			wires: (0..6).rev().collect(),
			angles: [0.25, -0.125]
				.into_iter()
				.map(|radians| RoutineAngle::Bound {
					radians,
					target: None,
				})
				.collect(),
		}),
		modifiers: CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	};
	for output in body.linear_outputs.iter_mut().take(6) {
		let result = values.allocate_linear(LinearType::Qubit)?;
		site.linear_operands.push(*output);
		*output = result.id;
		site.linear_results.push(result);
	}
	body.instructions.push(site);
	program.routines.push(ssa::Routine {
		id: program.entry,
		name: String::new(),
		parameters: program.slots.iter().map(|slot| slot.id).collect(),
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(body),
	});
	let linked = link(
		&program,
		&Captures::default(),
		&[Import::new(import, &child)],
		limits,
	)?;
	let owner = linked.verified();
	let checked = owner
		.program()
		.clone()
		.verify_with_captures(owner.captures().clone(), limits)?;
	expect_ne!(checked.snapshot(), owner.snapshot());
	for basis in 0..64 {
		let bits = std::array::from_fn::<_, 6, _>(|index| basis & (1 << index) != 0);
		// The phase is 2a + b = 3/8. The outer adjoint reverses each sign.
		let expected = match bits {
			[false, true, false, true, false, _] => 0.75,
			[false, true, true, false, true, _] => -1.125,
			_ => 0.0,
		};
		for snapshot in [owner, &checked] {
			let table = snapshot.program();
			expect_eq!(phase(table, table.entry, &bits, &[])?, expected);
		}
	}
	Ok(())
}
