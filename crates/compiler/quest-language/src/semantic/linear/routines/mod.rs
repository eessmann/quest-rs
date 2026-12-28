//! Preserve caller work and its source order on the untrusted routine candidate.
mod gate;
#[cfg(test)]
mod tests;
use gate::Gate;
use std::collections::{BTreeMap, BTreeSet};

use super::{CompileLimits, Destination, SemanticError, Values, budget::bytes, ssa};
use crate::{
	routine::link::Import,
	semantic::{draft, validate::GateDecisions},
	ssa::{
		CallModifiers, GateModifier, PowerFactor, RegionId, Repetition, Routine, RoutineBody,
		RoutineId, RoutineKind, Type,
	},
};

impl Destination for RoutineId {
	type Modifiers = CallModifiers<Repetition>;
	type Facts = GateDecisions;
	fn id(region: RegionId) -> Self {
		Self::new(region.owner(), region.index())
	}
	fn modifiers(
		gates: &GateDecisions,
		raw: Vec<GateModifier>,
		repeat: ssa::RepeatCount,
		budget: &mut Values,
	) -> Result<Self::Modifiers, SemanticError> {
		let powers = power_ids(&raw);
		if powers.clone().all(|id| gates.powers.contains_key(&id)) {
			let fixed = coherent_modifiers(gates, &raw, repeat)?;
			return Ok(CallModifiers {
				controls: fixed.controls,
				adjoint: fixed.adjoint,
				repeat: Repetition::Fixed(fixed.repeat),
			});
		}

		// Resolve the entire product on the chosen path. A dynamic zero
		// can prevent a later overflow. Include check storage before
		// growing a checked take, independent of the loop's trip count.
		let count = powers.clone().count();
		budget.charge(
			count,
			bytes(
				count,
				const { size_of::<PowerFactor>() + 2 * size_of::<ssa::Check>() },
			)?,
		)?;
		let mut factors = Vec::with_capacity(count);
		for id in powers {
			factors.push(match gates.powers.get(&id) {
				Some(&value) => PowerFactor::Known(value),
				None => PowerFactor::Value(id),
			});
		}
		let (controls, adjoint) = signs(&raw);
		Ok(CallModifiers {
			controls,
			adjoint,
			repeat: Repetition::Loop(factors),
		})
	}
	fn powers(modifiers: &Self::Modifiers) -> impl Iterator<Item = ssa::ValueId> {
		modifiers.repeat.powers()
	}
	fn may_invert(_: &Self::Modifiers) -> bool {
		// Raw exactness requirements have already been checked.
		false
	}
	fn inline(gate: bool) -> bool {
		gate
	}
}

fn power_ids(raw: &[GateModifier]) -> impl Iterator<Item = ssa::ValueId> + Clone {
	raw.iter().filter_map(|modifier| match modifier {
		GateModifier::Power(id) => Some(*id),
		_ => None,
	})
}

fn signs(raw: &[GateModifier]) -> (Vec<crate::quantum::ControlState>, bool) {
	use crate::quantum::ControlState;
	let mut controls = Vec::new();
	let mut adjoint = false;
	for modifier in raw {
		match *modifier {
			GateModifier::Inverse | GateModifier::Adjoint => adjoint = !adjoint,
			GateModifier::Power(_) => {}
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
	(controls, adjoint)
}

fn coherent_modifiers(
	gates: &GateDecisions,
	raw: &[GateModifier],
	repeat: ssa::RepeatCount,
) -> Result<CallModifiers, SemanticError> {
	let mut product = 1_i128;
	for id in power_ids(raw) {
		let factor = gates
			.powers
			.get(&id)
			.ok_or_else(|| SemanticError::invalid("unresolved power inside a gate"))?;
		product = product
			.checked_mul(*factor)
			.ok_or_else(|| SemanticError::budget("gate power product overflow"))?;
	}
	let magnitude = usize::try_from(product.unsigned_abs())
		.map_err(|_| SemanticError::budget("gate repetition count overflow"))?;
	let (controls, adjoint) = signs(raw);
	Ok(CallModifiers {
		controls,
		adjoint: adjoint ^ (product < 0),
		repeat: repeat.checked_mul(magnitude)?,
	})
}

pub(in crate::semantic) fn lower(
	program: draft::Program,
	gates: &GateDecisions,
	imports: &[Import<'_>],
	limits: CompileLimits,
) -> Result<ssa::RoutineProgram, SemanticError> {
	lower_work(program, gates, imports, limits).map(|(candidate, _)| candidate)
}

fn ordered_imports(imports: &[Import<'_>]) -> Result<BTreeSet<RoutineId>, SemanticError> {
	let mut effects = BTreeSet::new();
	for import in imports {
		if import.requires_order()? {
			effects.insert(import.local());
		}
	}
	Ok(effects)
}

pub(in crate::semantic) fn lower_work(
	mut program: draft::Program,
	gates: &GateDecisions,
	imports: &[Import<'_>],
	limits: CompileLimits,
) -> Result<(ssa::RoutineProgram, usize), SemanticError> {
	let mut values = admit(&program, gates, limits)?;
	// The order and numerical sets include declared IDs outside the table.
	values.charge(imports.len(), bytes(imports.len(), 1024)?)?;
	let mut names = gate::Names::new(&program)?;
	let mut bodies = BTreeMap::new();
	let mut work = BTreeMap::new();
	let mut effects = ordered_imports(imports)?;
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
			gates,
			&mut names,
			&mut values,
		)?;
		for child in gate.calls() {
			callers.entry(child).or_default().push(id);
		}
		if gate.ordered {
			effects.insert(id);
		}
		bodies.insert(id, gate.body);
		work.insert(id, gate.work);
	}
	let numerical = super::order::calling(
		&callers,
		imports
			.iter()
			.filter(|import| import.kind() == RoutineKind::Numerical)
			.map(Import::local)
			.collect(),
	);
	let source = block_sources(&program, work);
	let program = crate::semantic::cfg::prune(program)?;
	let mut blocks = super::blocks::<RoutineId>(
		program.blocks,
		&program.regions,
		&program.slots,
		&mut values,
		gates,
	)?;
	let mut routines = Vec::with_capacity(program.regions.len());
	for region in program.regions {
		let (kind, body) = if region.gate {
			let mut body = bodies
				.remove(&RoutineId::id(region.id))
				.ok_or_else(|| SemanticError::invalid("missing coherent definition"))?;
			body.bindings = Some(region.entry);
			let kind = if numerical.contains(&RoutineId::id(region.id)) {
				RoutineKind::Numerical
			} else {
				RoutineKind::Unitary
			};
			(kind, RoutineBody::Coherent(body))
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
	values.order(&mut blocks, callers, effects, BTreeSet::new(), |id| {
		routines
			.get(id.index())
			.is_some_and(|row| row.result != Type::Void)
	})?;
	let slots = program.slots.into_iter().map(slot).collect();
	Ok((
		ssa::RoutineProgram {
			source,
			id: program.id,
			angle_owner: crate::quantum::program::fresh_program_owner()
				.map_err(|_| SemanticError::budget("routine angle identity exhausted"))?,
			entry: RoutineId::id(program.entry),
			routines,
			blocks,
			slots,
		},
		values.nodes,
	))
}

// Gate entries become scalar blocks. Keep original coordinates for
// every retained CFG block, including those after a pruned gate arm.
fn block_sources(
	program: &crate::semantic::draft::Program,
	mut work: BTreeMap<RoutineId, Vec<ssa::bindings::BindingBlock>>,
) -> Vec<Option<ssa::bindings::BlockSource>> {
	program
		.blocks
		.iter()
		.filter(|block| {
			program
				.regions
				.get(block.region.index())
				.is_some_and(|row| !row.gate || row.entry == block.id)
		})
		.map(|block| {
			let routine = RoutineId::id(block.region);
			Some(ssa::bindings::BlockSource {
				routine,
				index: block.id.index(),
				path: work.remove(&routine).unwrap_or_default(),
			})
		})
		.collect()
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
