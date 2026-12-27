//! Lower checked source into a private candidate ahead of caller verification.
mod gate;
#[cfg(test)]
mod tests;
use gate::Gate;
use std::collections::{BTreeMap, BTreeSet};

use super::{CompileLimits, Destination, SemanticError, Values, budget::bytes, ssa};
use crate::{
	semantic::{compile::CheckedDraft, validate::GateDecisions},
	ssa::{
		CallModifiers, GateModifier, RegionId, Routine, RoutineBody, RoutineId, RoutineKind, Type,
	},
};

struct Lowered {
	program: ssa::RoutineProgram,
	// The old interpreter reports source blocks, even when selecting
	// gate arms removed some of them from the new block table.
	#[cfg_attr(test, expect(dead_code, reason = "pending caller verification"))]
	source_blocks: Vec<ssa::BlockId>,
	#[cfg_attr(test, expect(dead_code, reason = "pending caller verification"))]
	work: BTreeMap<RoutineId, Vec<gate::SourceBlock>>,
}

impl Destination for RoutineId {
	type Modifiers = CallModifiers;
	type Facts = GateDecisions;
	fn id(region: RegionId) -> Self {
		Self::new(region.owner(), region.index())
	}
	fn modifiers(
		gates: &GateDecisions,
		raw: Vec<GateModifier>,
	) -> Result<CallModifiers, SemanticError> {
		use crate::quantum::ControlState;
		let mut controls = Vec::new();
		let mut adjoint = false;
		let mut product = 1i128;
		for modifier in raw {
			match modifier {
				GateModifier::Inverse | GateModifier::Adjoint => adjoint = !adjoint,
				GateModifier::Power(id) => {
					let factor = gates.powers.get(&id).ok_or_else(|| {
						SemanticError::new(
							crate::semantic::ErrorKind::Capability,
							"dynamic power requires an effectful loop",
						)
					})?;
					product = product
						.checked_mul(*factor)
						.ok_or_else(|| SemanticError::budget("gate power product overflow"))?;
				}
				GateModifier::Control { positive, count } => {
					let state = if positive {
						ControlState::One
					} else {
						ControlState::Zero
					};
					controls.extend(std::iter::repeat_n(state, count));
				}
			}
		}
		let magnitude = usize::try_from(product.unsigned_abs())
			.map_err(|_| SemanticError::budget("gate repetition count overflow"))?;
		Ok(CallModifiers {
			controls,
			adjoint: adjoint ^ (product < 0),
			repeat: ssa::RepeatCount::ONE.checked_mul(magnitude)?,
		})
	}
	fn checks(_: &Self::Modifiers) -> &[GateModifier] {
		&[]
	}
	fn inline(gate: bool) -> bool {
		gate
	}
}

fn lower(source: CheckedDraft, limits: CompileLimits) -> Result<Lowered, SemanticError> {
	let CheckedDraft { mut program, gates } = source;
	if let Some(requirement) = gates.exact_captures.values().next() {
		return Err(requirement.numerical_error());
	}
	let mut values = admit(&program, &gates, limits)?;
	let mut names = gate::Names::new(&program)?;
	let mut bodies = BTreeMap::new();
	let mut work = BTreeMap::new();
	let mut callers = super::order::Callers::new();
	for row in program.regions.iter().filter(|row| row.gate) {
		if row.oracle.is_some() {
			return Err(SemanticError::new(
				crate::semantic::ErrorKind::Capability,
				"source imports must be linked before publication",
			));
		}
		let id = RoutineId::id(row.id);
		let gate = Gate::new(row, &program.slots, &mut values)?.select(
			&mut program.blocks,
			row.entry,
			&gates,
			&mut names,
			&mut values,
		)?;
		for item in &gate.body.instructions {
			for binding in item.operation.bindings() {
				callers.entry(binding.routine).or_default().push(id);
			}
		}
		bodies.insert(id, gate.body);
		work.insert(id, gate.work);
	}
	let source_blocks = program
		.blocks
		.iter()
		.filter(|block| {
			program
				.regions
				.get(block.region.index())
				.is_some_and(|row| !row.gate || row.entry == block.id)
		})
		.map(|block| block.id)
		.collect();
	let program = crate::semantic::cfg::prune(program)?;
	let mut blocks = super::blocks::<RoutineId>(
		program.blocks,
		&program.regions,
		&program.slots,
		&mut values,
		&gates,
	)?;
	let mut routines = Vec::with_capacity(program.regions.len());
	for region in program.regions {
		let (kind, body) = if region.gate {
			let mut body = bodies
				.remove(&RoutineId::id(region.id))
				.ok_or_else(|| SemanticError::invalid("missing coherent definition"))?;
			body.bindings = Some(region.entry);
			(RoutineKind::Unitary, RoutineBody::Coherent(body))
		} else {
			(
				RoutineKind::Effectful,
				RoutineBody::ControlFlow {
					entry: region.entry,
				},
			)
		};
		routines.push(Routine {
			id: RoutineId::id(region.id),
			name: region.name,
			parameters: region.parameters,
			result: region.result,
			body,
			kind,
		});
	}
	values.order(&mut blocks, callers, BTreeSet::new(), |id| {
		routines
			.get(id.index())
			.is_some_and(|row| row.result != Type::Void)
	})?;
	let slots = program.slots.into_iter().map(slot).collect();
	Ok(Lowered {
		source_blocks,
		work,
		program: ssa::RoutineProgram {
			id: program.id,
			angle_owner: crate::quantum::program::fresh_program_owner()
				.map_err(|_| SemanticError::budget("routine angle identity exhausted"))?,
			entry: RoutineId::id(program.entry),
			routines,
			blocks,
			slots,
		},
	})
}

fn slot(slot: ssa::Slot) -> ssa::Slot<RoutineId> {
	ssa::Slot {
		id: slot.id,
		region: RoutineId::id(slot.region),
		name: slot.name,
		ty: slot.ty,
		mutable: slot.mutable,
		interface: slot.interface,
		reference: slot.reference,
	}
}

// Reserve both tables while the source block IDs, gate decisions and
// selected paths are still live. Scalar bindings replace each gate entry.
// The inline quantum body adds one block per definition, independent of
// the number of paths to it or the magnitude of a repetition.
fn admit(
	program: &crate::semantic::draft::Program,
	gates: &GateDecisions,
	limits: CompileLimits,
) -> Result<Values, SemanticError> {
	use crate::{diagnostic::ResourceKind, semantic::retained::sum};
	let mut values = Values::new(program, limits)?;
	let coherent = program.regions.iter().filter(|row| row.gate).count();
	let effectful = program
		.blocks
		.iter()
		.filter(|block| {
			program
				.regions
				.get(block.region.index())
				.is_some_and(|row| !row.gate)
		})
		.count();
	let count = sum([effectful, coherent, coherent])?;
	if count > limits.blocks {
		return Err(SemanticError::limit(
			ResourceKind::CompileBlocks,
			count,
			limits.blocks,
			"source routine blocks",
		));
	}
	// Include compacted block IDs, lookup tables and graph scratch.
	let decisions = sum([
		gates.branches.len(),
		gates.powers.len(),
		gates.exact_captures.len(),
	])?;
	values.charge(
		0,
		sum([
			bytes(program.regions.len(), size_of::<Routine>())?,
			bytes(coherent, 2048)?,
			bytes(program.blocks.len(), 256)?,
			bytes(decisions, 256)?,
		])?,
	)?;
	Ok(values)
}
