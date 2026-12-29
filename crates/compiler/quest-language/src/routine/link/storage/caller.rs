//! Check the original caller in its actual positions. Rebase only the
//! temporary, unverified source rows. Never rebuild a saved definition.
use super::super::{
	Bank, Plan, RoutineBody, RoutineProgram, Sources, admit::Admission, rebuild, sum,
};
use super::{Budget, Error, Linked, Result};
use crate::ssa::LinearId;

impl Linked {
	pub(crate) fn check_caller(&self, caller: RoutineProgram, budget: &mut Budget) -> Result<()> {
		let original = self.verified.program();
		if self.declarations().is_empty() {
			if caller.routines.len() != original.routines.len()
				|| caller.slots.len() != original.slots.len()
				|| caller.blocks.len() != original.blocks.len()
			{
				return Err(Error::invalid("unexpected nonlocal definition"));
			}
			budget.reserve(caller.retained_bytes()?)?;
			return caller.check_caller(original, budget);
		}
		if original
			.blocks
			.iter()
			.skip(caller.blocks.len())
			.any(|b| b.region.index() < caller.routines.len())
			|| original
				.slots
				.iter()
				.skip(caller.slots.len())
				.any(|s| s.region.index() < caller.routines.len())
		{
			return Err(Error::invalid("extra local caller records"));
		}
		// The temporary projection remains live during planning. Reserve
		// it before collecting any maps or work queues.
		let mut live = Budget(budget.0);
		live.reserve(caller.retained_bytes()?)?;
		let mut admission = Admission::start(&caller, live.0)?;
		let mut plan = Plan::collect(&caller, self.verified.captures(), &[], &mut admission)?;
		let lineage = self.lineage.as_ref().ok_or_else(super::invalid)?;
		admission.index(lineage.declarations.len())?;
		if lineage
			.origins
			.first_key_value()
			.is_none_or(|(id, _)| id.index() != caller.routines.len())
		{
			return Err(super::invalid());
		}
		admission.index(lineage.procedures.len())?;
		for (&index, &count) in &lineage.procedures {
			let id = index
				.checked_sub(caller.routines.len())
				.and_then(|i| lineage.declarations.get(i))
				.ok_or_else(super::invalid)?;
			let row = original.routine(*id).ok_or_else(super::invalid)?;
			if !matches!(row.body, RoutineBody::ControlFlow { .. })
				|| (count.get() == 0 && row.result != crate::ssa::Type::Void)
			{
				return Err(Error::invalid("invalid procedure repetition"));
			}
			plan.procedures.insert(index, count);
		}
		for (i, &target) in lineage.declarations.iter().enumerate() {
			let local = caller.routine_id(sum([caller.routines.len(), i])?);
			plan.ids.insert((None, local), target.index());
		}
		admission.copies(&plan, None)?;
		let (mut projected, _, _) = rebuild(
			&plan,
			Bank::default(),
			Sources::new(),
			None,
			admission.remaining,
		)?;
		budget.0.nodes = admission.remaining.nodes;
		drop(plan);
		drop(caller);
		// The linker assigns linear identities to every CFG before every
		// coherent body. Account for the intervening imported CFGs by count.
		let mut gap = 0;
		for block in original.blocks.iter().skip(projected.blocks.len()) {
			budget.work(block.instructions.len())?;
			gap = sum([gap, block.linear_arguments.len()])?;
			for item in &block.instructions {
				gap = sum([
					gap,
					item.linear_results.len(),
					usize::from(item.order.is_some()),
				])?;
			}
		}
		if gap != 0 {
			let offset = |id: &mut LinearId| -> Result<()> {
				*id = LinearId::new(id.owner(), sum([id.index(), gap])?);
				Ok(())
			};
			for row in &mut projected.routines {
				if let RoutineBody::Coherent(body) = &mut row.body {
					for value in &mut body.linear_arguments {
						offset(&mut value.id)?;
					}
					for item in &mut body.instructions {
						item.linear_operands.iter_mut().try_for_each(offset)?;
						for value in &mut item.linear_results {
							offset(&mut value.id)?;
						}
					}
					body.linear_outputs.iter_mut().try_for_each(offset)?;
				}
			}
		}
		budget.reserve(projected.retained_bytes()?)?;
		projected.check_caller(original, budget)
	}
}
