//! Compact a verified program after the compiler selects branch outcomes.
//! Only the compiler establishes that those selections preserve behavior.
use super::{Bank, Plan, Result, Source, Sources, admit::Admission, cfg::Block, rebuild};
use crate::{
	semantic::{CompileLimits, SemanticError},
	ssa::{
		BlockHandle, BlockId, InstructionKind as K, RoutineBody, RoutineId, Terminator, Type,
		VerifiedRoutineProgram,
	},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Selection {
	blocks: Blocks,
	ordered: BTreeSet<RoutineId>,
}

struct Blocks {
	choices: BTreeMap<BlockId, (bool, BlockId)>,
	live: BTreeSet<BlockId>,
}

impl Blocks {
	fn new(
		owner: &VerifiedRoutineProgram,
		decisions: &[(BlockHandle, bool)],
		admission: &mut Admission,
	) -> Result<Self> {
		admission.index(decisions.len())?;
		let mut choices = BTreeMap::new();
		for &(handle, take_then) in decisions {
			let Some(Terminator::Branch {
				then_edge,
				else_edge,
				..
			}) = owner.block(handle).and_then(|b| b.terminator.as_ref())
			else {
				return Err(SemanticError::invalid(
					"expected a branch from this snapshot",
				));
			};
			let target = if take_then { then_edge } else { else_edge }.target;
			if choices.insert(handle.id(), (take_then, target)).is_some() {
				return Err(SemanticError::invalid("duplicate branch selection"));
			}
		}

		// First restrict the CFG of each definition. Only surviving blocks
		// can contribute calls to the closure rooted at the program entry.
		let table = owner.program();
		let mut pending = table
			.routines
			.iter()
			.filter_map(|row| match &row.body {
				RoutineBody::ControlFlow { entry } => Some(*entry),
				RoutineBody::Coherent(body) => body.bindings,
			})
			.collect::<Vec<_>>();
		let mut live = BTreeSet::new();
		while let Some(id) = pending.pop() {
			if !live.insert(id) {
				continue;
			}
			if let Some(&(_, target)) = choices.get(&id) {
				pending.push(target);
			} else {
				let block = table
					.blocks
					.get(id.index())
					.ok_or_else(|| SemanticError::invalid("missing block"))?;
				pending.extend(block.successors().map(|(edge, _)| edge.target));
			}
		}
		Ok(Self { choices, live })
	}
}

impl Selection {
	// Filter the verified predecessor sets before rebasing. Both arms can
	// reach the same block while carrying different classical arguments.
	pub(super) fn apply(&self, block: &mut Block) -> Result<()> {
		block.predecessors.retain(|id| {
			self.blocks.live.contains(id)
				&& self
					.blocks
					.choices
					.get(id)
					.is_none_or(|&(_, target)| target == block.id)
		});
		if let Some(&(take_then, _)) = self.blocks.choices.get(&block.id) {
			let Some(Terminator::Branch {
				then_edge,
				else_edge,
				..
			}) = block.terminator.take()
			else {
				return Err(SemanticError::invalid("missing selected branch"));
			};
			block.terminator = Some(Terminator::Jump(if take_then {
				then_edge
			} else {
				else_edge
			}));
		}
		let mut current = block
			.linear_arguments
			.last()
			.ok_or_else(|| SemanticError::invalid("missing order argument"))?
			.id;
		for item in &mut block.instructions {
			if let K::Call {
				region,
				memory: None,
				..
			} = item.kind
				&& !self.ordered.contains(&region)
			{
				item.order = None;
			}
			if let Some(order) = &mut item.order {
				order.input = current;
				current = order.output;
			}
		}
		*block
			.linear_outputs
			.last_mut()
			.ok_or_else(|| SemanticError::invalid("missing outgoing order token"))? = current;
		Ok(())
	}
}

// Surviving instructions can lose order only at calls into edited procedures.
// Start with independently checked coherent bindings and local CFG effects.
// All calls participate, including those with no backend requirements.
fn ordered(
	owner: &VerifiedRoutineProgram,
	plan: &Plan<'_>,
	admission: &mut Admission,
) -> Result<BTreeSet<RoutineId>> {
	admission.index(plan.rows.len())?;
	let mut effects = BTreeSet::new();
	for (_, row) in &plan.rows {
		if matches!(row.body, RoutineBody::Coherent(_))
			&& owner
				.requires_order(row.id)
				.ok_or_else(|| SemanticError::invalid("unknown coherent definition"))?
		{
			effects.insert(row.id);
		}
	}

	let mut callers = BTreeMap::<RoutineId, Vec<RoutineId>>::new();
	for (_, block) in &plan.blocks {
		if matches!(block.terminator, Some(Terminator::End { .. }))
			&& owner
				.program()
				.routine(block.region)
				.is_some_and(|row| row.result != Type::Void)
		{
			effects.insert(block.region);
		}
		for item in &block.instructions {
			let local = if let K::Call { region, memory, .. } = item.kind {
				admission.index(1)?;
				callers.entry(region).or_default().push(block.region);
				memory.is_some()
			} else {
				item.order.is_some()
			};
			if local {
				effects.insert(block.region);
			}
		}
	}

	let mut pending = effects.iter().copied().collect::<Vec<_>>();
	while let Some(child) = pending.pop() {
		for &caller in callers.get(&child).into_iter().flatten() {
			if effects.insert(caller) {
				pending.push(caller);
			}
		}
	}
	Ok(effects)
}

impl VerifiedRoutineProgram {
	/// Keep only definitions referenced from selected blocks. The original
	/// remains available even when the new candidate fails verification.
	/// # Errors
	/// Rejects stale or duplicate decisions, exhausted limits and invalid edits.
	#[doc(hidden)]
	pub fn prune(&self, decisions: &[(BlockHandle, bool)], limits: CompileLimits) -> Result<Self> {
		let mut admission = Admission::pruning(self, limits)?;
		let blocks = Blocks::new(self, decisions, &mut admission)?;
		let table = self.program();
		let source = Source::template(table, self.captures());
		let mut plan = Plan::default();
		plan.sources.push(source);
		plan.include(source, table.entry)?;
		plan.closure(0, &mut admission, |id| blocks.live.contains(&id))?;
		if decisions.is_empty()
			&& plan.rows.len() == table.routines.len()
			&& plan.blocks.len() == table.blocks.len()
		{
			self.admit_unchanged(limits)?;
			return Ok(self.clone());
		}
		// Preserve source order even when a later declaration calls an
		// earlier one. Definition order also determines worker seeds.
		plan.rows.sort_unstable_by_key(|(_, row)| row.id);
		for (index, (_, row)) in plan.rows.iter().enumerate() {
			plan.ids.insert(source.origin(row.id), index);
		}
		let selection = Selection {
			blocks,
			ordered: ordered(self, &plan, &mut admission)?,
		};
		admission.copies(&plan, None)?;
		let (program, _, _) = rebuild(
			&plan,
			Bank::default(),
			Sources::new(),
			Some(&selection),
			limits,
		)?;
		program.verify_with_captures(self.captures().clone(), admission.recheck(self)?)
	}
}
