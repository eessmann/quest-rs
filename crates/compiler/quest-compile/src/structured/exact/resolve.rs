//! Static wire resolution, memory-token remapping, and SSA gate emission.
use super::{Budget, Context, ResolvedGate, Result, Wire};
use crate::LanguageError;
use quest_language::{
	GateKind as G,
	ssa::{self, GateModifier as M, InstructionKind as K, Place, ValueId},
};
use std::collections::{BTreeMap, BTreeSet};

pub fn wire(place: &Place, context: &Context<'_>) -> Option<Wire> {
	let slot = context.slots.get(place.slot.index())?;
	if slot.reference
		&& !(slot.interface == ssa::Interface::Parameter
			&& slot.mutable
			&& slot.ty == ssa::Type::Qubit(1))
	{
		return None;
	}
	let ssa::Type::Qubit(count) = slot.ty else {
		return None;
	};
	let index = match place.indices.as_slice() {
		[] if count == 1 => 0,
		[index] => context.constants.get(index)?.to_index(count).ok()?,
		_ => return None,
	};
	Some(Wire {
		slot: place.slot,
		index,
	})
}
pub fn gate(item: &ssa::Instruction, context: &Context<'_>) -> Option<ResolvedGate> {
	let K::Gate {
		gate,
		arguments,
		operands,
		modifiers,
		..
	} = &item.kind
	else {
		return None;
	};
	let parameters = arguments
		.iter()
		.map(|id| {
			context
				.constants
				.get(id)?
				.to_f64()
				.ok()
				.filter(|value| value.is_finite())
				.map(f64::to_bits)
		})
		.collect::<Option<Vec<_>>>()?;
	let wires = operands
		.iter()
		.map(|place| wire(place, context))
		.collect::<Option<Vec<_>>>()?;
	if wires.iter().collect::<BTreeSet<_>>().len() != wires.len() {
		return None;
	}
	let (gate, controls, inverse) = normalize(*gate, modifiers)?;
	Some(ResolvedGate {
		gate,
		arguments: arguments.clone(),
		parameters,
		places: operands.clone(),
		wires,
		controls,
		inverse,
		span: item.span,
	})
}
pub fn normalize(gate: G, modifiers: &[M]) -> Option<(G, Vec<bool>, bool)> {
	let mut inverse = false;
	let mut controls = vec![];
	for modifier in modifiers {
		match modifier {
			M::Inverse | M::Adjoint => inverse = !inverse,
			M::Control { positive, count } => {
				controls.extend(std::iter::repeat_n(*positive, *count));
			}
			M::Power(_) => return None,
		}
	}
	controls.extend(std::iter::repeat_n(
		true,
		gate.definition().intrinsic_controls,
	));
	let (gate, inverse) = canonical(gate, inverse);
	Some((gate, controls, inverse))
}

pub(super) const fn canonical(gate: G, mut inverse: bool) -> (G, bool) {
	let gate = match gate {
		G::Cx | G::Ccx => G::X,
		G::Cy => G::Y,
		G::Cz => G::Z,
		G::Sdg => {
			inverse = !inverse;
			G::S
		}
		G::Tdg => {
			inverse = !inverse;
			G::T
		}
		G::Sxdg => {
			inverse = !inverse;
			G::Sx
		}
		value => value,
	};
	if self_inverse(gate) {
		inverse = false;
	}
	(gate, inverse)
}
pub(super) const fn self_inverse(gate: G) -> bool {
	matches!(
		gate.definition().adjoint,
		quest_language::gates::Adjoint::SelfInverse
	)
}

pub fn memory_result(item: &ssa::Instruction) -> Result<ValueId> {
	let [result] = item.results.as_slice() else {
		return Err(LanguageError::Unsupported("gate memory signature").into());
	};
	if result.ty != ssa::Type::Memory {
		return Err(LanguageError::Unsupported("gate memory type").into());
	}
	Ok(result.id)
}
pub fn emit(gate: ResolvedGate, template: &ssa::Instruction, memory: ValueId) -> ssa::Instruction {
	let mut modifiers = gate
		.controls
		.into_iter()
		.map(|positive| M::Control { positive, count: 1 })
		.collect::<Vec<_>>();
	if gate.inverse {
		modifiers.push(M::Inverse);
	}
	let kind = K::Gate {
		gate: gate.gate,
		arguments: gate.arguments,
		operands: gate.places,
		modifiers,
		memory,
	};
	ssa::Instruction {
		results: template.results.clone(),
		effect: kind.effect(),
		accesses: kind.accesses(),
		kind,
		span: gate.span,
	}
}

pub fn resolve(
	mut id: ValueId,
	replacements: &BTreeMap<ValueId, ValueId>,
	budget: &mut Budget,
) -> Result<ValueId> {
	for _ in 0..=replacements.len() {
		budget.charge(1)?;
		if let Some(&next) = replacements.get(&id) {
			id = next;
		} else {
			return Ok(id);
		}
	}
	Err(LanguageError::Unsupported("cyclic memory replacement").into())
}
pub fn remap(
	program: &mut ssa::Program,
	replacements: &BTreeMap<ValueId, ValueId>,
	budget: &mut Budget,
) -> Result<()> {
	for block in &mut program.blocks {
		for item in &mut block.instructions {
			budget.charge(1)?;
			match &mut item.kind {
				K::Assert { memory, .. }
				| K::Input { memory, .. }
				| K::AllocateArray { memory, .. }
				| K::Allocate { memory, .. }
				| K::Load { memory, .. }
				| K::Store { memory, .. }
				| K::Call { memory, .. }
				| K::Gate { memory, .. }
				| K::Measure { memory, .. }
				| K::Reset { memory, .. }
				| K::Payload { memory, .. }
				| K::Barrier { memory, .. } => *memory = resolve(*memory, replacements, budget)?,
				_ => {}
			}
			item.effect = item.kind.effect();
			item.accesses = item.kind.accesses();
		}
		let mut edge = |edge: &mut ssa::Edge| -> Result<()> {
			for id in &mut edge.arguments {
				*id = resolve(*id, replacements, budget)?;
			}
			Ok(())
		};
		match &mut block.terminator {
			Some(ssa::Terminator::Jump(value)) => edge(value)?,
			Some(ssa::Terminator::Branch {
				then_edge,
				else_edge,
				..
			}) => {
				edge(then_edge)?;
				edge(else_edge)?;
			}
			Some(ssa::Terminator::Return { memory, .. } | ssa::Terminator::End { memory }) => {
				*memory = resolve(*memory, replacements, budget)?;
			}
			None => {}
		}
	}
	Ok(())
}
