//! Reconnect the surviving order tokens after eliminating classical work.
use quest_language::{
	semantic::SemanticError,
	ssa::{
		Block, GateModifier, Instruction, InstructionKind as K, Program, RegionId, Terminator, Type,
	},
};
use std::collections::{BTreeMap, BTreeSet};

pub fn reconnect(block: &mut Block) -> Result<(), SemanticError> {
	let mut current = block
		.linear_arguments
		.last()
		.ok_or_else(|| SemanticError::invalid("missing incoming order token"))?
		.id;
	for step in block
		.instructions
		.iter_mut()
		.filter_map(|item| item.order.as_mut())
	{
		step.input = current;
		current = step.output;
	}
	*block
		.linear_outputs
		.last_mut()
		.ok_or_else(|| SemanticError::invalid("missing outgoing order token"))? = current;
	Ok(())
}

type Callers = BTreeMap<RegionId, Vec<RegionId>>;

fn propagate(callers: &Callers, roots: impl Iterator<Item = RegionId>) -> BTreeSet<RegionId> {
	let mut live = roots.collect::<BTreeSet<_>>();
	let mut pending = live.iter().copied().collect::<Vec<_>>();
	while let Some(id) = pending.pop() {
		for &caller in callers.get(&id).into_iter().flatten() {
			if live.insert(caller) {
				pending.push(caller);
			}
		}
	}
	live
}

// These edits can only remove effects. A surviving non-call already has the right
// order status. Reference access and inversion of a numerical oracle can
// still fail at the call itself even when its callee has become unordered.
fn local(item: &Instruction, numerical: &BTreeSet<RegionId>) -> bool {
	if let K::Call {
		region,
		memory,
		modifiers,
		..
	} = &item.kind
	{
		memory.is_some()
			|| (numerical.contains(region)
				&& modifiers
					.iter()
					.any(|m| matches!(m, GateModifier::Inverse | GateModifier::Power(_))))
	} else {
		item.order.is_some()
	}
}

pub(super) fn repair(program: &mut Program) -> Result<(), SemanticError> {
	let mut callers = Callers::new();
	for block in &program.blocks {
		for item in &block.instructions {
			if let K::Call { region, .. } = item.kind {
				callers.entry(region).or_default().push(block.region);
			}
		}
	}
	let numerical = propagate(
		&callers,
		program
			.regions
			.iter()
			.filter(|r| r.oracle.is_some())
			.map(|r| r.id),
	);
	let ordered = propagate(
		&callers,
		program
			.blocks
			.iter()
			.filter(|block| {
				block
					.instructions
					.iter()
					.any(|item| local(item, &numerical))
					// Folding the last instruction cannot remove the failure
					// of ending a function without its declared result.
					|| (matches!(block.terminator, Some(Terminator::End { .. }))
						&& program.regions.get(block.region.index()).is_some_and(|r| r.result != Type::Void))
			})
			.map(|block| block.region),
	);
	for block in &mut program.blocks {
		for item in &mut block.instructions {
			if let K::Call { region, .. } = item.kind
				&& !ordered.contains(&region)
				&& !local(item, &numerical)
			{
				item.order = None;
			}
		}
		reconnect(block)?;
	}
	Ok(())
}
