//! Reconnect the surviving order tokens after eliminating classical work.
use quest_language::{
	semantic::SemanticError,
	ssa::{
		Block, GateModifier, Instruction, InstructionKind as K, Program, RegionId, Terminator, Type,
	},
};
use std::collections::{BTreeMap, BTreeSet};

pub fn reconnect<R, M>(block: &mut Block<R, M>) -> Result<(), SemanticError> {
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

type Callers<R> = BTreeMap<R, Vec<R>>;

fn propagate<R: Copy + Ord>(callers: &Callers<R>, roots: impl Iterator<Item = R>) -> BTreeSet<R> {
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

fn callers<R: Copy + Ord, M>(blocks: &[Block<R, M>]) -> Callers<R> {
	let mut callers = Callers::new();
	for block in blocks {
		for item in &block.instructions {
			if let K::Call { region, .. } = item.kind {
				callers.entry(region).or_default().push(block.region);
			}
		}
	}
	callers
}

pub(super) fn repair(program: &mut Program) -> Result<(), SemanticError> {
	let callers = callers(&program.blocks);
	let numerical = propagate(
		&callers,
		program
			.regions
			.iter()
			.filter(|r| r.oracle.is_some())
			.map(|r| r.id),
	);
	repair_calls(
		&mut program.blocks,
		&callers,
		std::iter::empty(),
		|id| {
			program
				.regions
				.get(id.index())
				.is_some_and(|r| r.result != Type::Void)
		},
		|item| local(item, &numerical),
	)
}

pub(super) fn repair_routines(
	owner: &quest_language::ssa::VerifiedRoutineProgram,
	program: &mut quest_language::ssa::RoutineProgram,
) -> Result<(), SemanticError> {
	use quest_language::ssa::RoutineBody;
	// Only CFG scalars changed. Keep all caller obligations of unedited
	// coherent definitions, including collisions invisible in the wire body.
	let roots = program.routines.iter().filter_map(|row| {
		(matches!(row.body, RoutineBody::Coherent(_)) && owner.requires_order(row.id) == Some(true))
			.then_some(row.id)
	});
	let callers = callers(&program.blocks);
	repair_calls(
		&mut program.blocks,
		&callers,
		roots,
		|id| {
			program
				.routines
				.get(id.index())
				.is_some_and(|r| r.result != Type::Void)
		},
		|item| match item.kind {
			K::Call { memory, .. } => memory.is_some(),
			_ => item.order.is_some(),
		},
	)
}

fn repair_calls<R: Copy + Ord, M>(
	blocks: &mut [Block<R, M>],
	callers: &Callers<R>,
	roots: impl Iterator<Item = R>,
	nonvoid: impl Fn(R) -> bool,
	local: impl Fn(&Instruction<R, M>) -> bool,
) -> Result<(), SemanticError> {
	let effects = blocks
		.iter()
		.filter(|block| {
			block.instructions.iter().any(&local)
		// Reaching end without the promised result still fails.
		|| (matches!(block.terminator, Some(Terminator::End { .. })) && nonvoid(block.region))
		})
		.map(|block| block.region);
	let ordered = propagate(callers, roots.chain(effects));
	for block in blocks {
		for item in &mut block.instructions {
			if let K::Call { region, .. } = item.kind
				&& !ordered.contains(&region)
				&& !local(item)
			{
				item.order = None;
			}
		}
		reconnect(block)?;
	}
	Ok(())
}
