//! Check the exact ordered closure, independent of execution reachability.
use super::{Budget, Pending, Result, RoutineId, invalid};
use crate::ssa::{
	CoherentOperation, InstructionKind, RoutineAngle, RoutineBody, RoutineProgram, Type,
	bindings::{Action, Site, Target},
};
use crate::{angle::AngleExpr, semantic::retained::sum, symbolic::storage::Kind};

impl Pending {
	pub(super) fn closure(&self, p: &RoutineProgram, budget: &mut Budget) -> Result<()> {
		let origins = &self.lineage.origins;
		let start = origins.first_key_value().ok_or_else(invalid)?.0.index();
		let end = sum([start, origins.len()])?;
		let rows = p.routines.get(start..end).ok_or_else(invalid)?;
		if !rows.iter().map(|r| &r.id).eq(origins.keys()) {
			return Err(invalid());
		}
		let mut scratch = Budget(budget.0);
		scratch.work(sum([
			self.declarations.len(),
			p.blocks.len(),
			p.routines.len(),
		])?)?;
		// Index blocks once, since a CFG can follow many earlier definitions.
		let mut by_row = Vec::new();
		scratch.grow(&mut by_row, rows.len())?;
		by_row.resize_with(rows.len(), Vec::new);
		for block in &p.blocks {
			if let Some(index) = block.region.index().checked_sub(start) {
				let group = by_row.get_mut(index).ok_or_else(invalid)?;
				scratch.grow(group, 1)?;
				group.push(block);
			}
		}
		let mut next = start;
		let include = |id: RoutineId, next: usize| -> Result<usize> {
			if !origins.contains_key(&id) || id.index() > next {
				return Err(invalid());
			}
			if id.index() == next {
				sum([next, 1])
			} else {
				Ok(next)
			}
		};
		let mut forward = end;
		for &id in &self.declarations {
			if id.index() == forward {
				next = include(forwarded(p, id, &mut scratch)?, next)?;
				forward = sum([forward, 1])?;
			} else {
				next = include(id, next)?;
			}
		}
		if forward != p.routines.len() {
			return Err(invalid());
		}
		// Already scheduled aliases cost no further visits. Include both
		// arms and collision-only source calls, even at zero repetitions.
		for (row, blocks) in rows.iter().zip(by_row) {
			if row.id.index() >= next {
				return Err(invalid());
			}
			if let RoutineBody::Coherent(body) = &row.body {
				scratch.work(body.instructions.len())?;
				for child in body
					.instructions
					.iter()
					.flat_map(|i| i.operation.bindings())
				{
					next = include(child.routine, next)?;
				}
			}
			for b in &blocks {
				if let Some(Some(record)) = p.source.get(b.id.index()) {
					for part in &record.path {
						scratch.work(part.steps.len())?;
						for step in &part.steps {
							if let Action::Quantum {
								target: Target::Call(id),
								site: Site::Collision(_),
								..
							} = step.action
							{
								next = include(id, next)?;
							}
						}
					}
				}
			}
			for b in blocks {
				scratch.work(b.instructions.len())?;
				for item in &b.instructions {
					if let InstructionKind::Call { region, .. } = item.kind {
						next = include(region, next)?;
					}
				}
			}
		}
		if next != end {
			return Err(invalid());
		}
		budget.0.nodes = scratch.0.nodes;
		Ok(())
	}
}

// A local forwarding declaration has exactly one child. All its wire and
// angle arguments pass straight through, apart from its control suffix.
fn forwarded(p: &RoutineProgram, id: RoutineId, budget: &mut Budget) -> Result<RoutineId> {
	let row = p.routine(id).ok_or_else(invalid)?;
	let RoutineBody::Coherent(body) = &row.body else {
		return Err(invalid());
	};
	let [call] = body.instructions.as_slice() else {
		return Err(invalid());
	};
	let CoherentOperation::Call(binding) = &call.operation else {
		return Err(invalid());
	};
	budget.work(row.parameters.len())?;
	if body.bindings.is_some()
		|| !body.phase.is_empty()
		|| call.span.is_some()
		|| !row.name.is_empty()
		|| !binding.wires.iter().copied().eq(0..binding.wires.len())
		|| !call.linear_operands.iter().copied().eq(body
			.linear_arguments
			.iter()
			.take(call.linear_operands.len())
			.map(|v| v.id))
	{
		return Err(invalid());
	}
	let mut parameters = row.parameters.iter().filter(|s| {
		p.slots
			.get(s.index())
			.is_some_and(|s| !matches!(s.ty, Type::Qubit(_)))
	});
	for angle in &binding.angles {
		let RoutineAngle::Expression(angle) = angle else {
			return Err(invalid());
		};
		let AngleExpr::Symbolic(expr) = angle.expression() else {
			return Err(invalid());
		};
		let Kind::Parameter(symbol) = &expr.source().kind else {
			return Err(invalid());
		};
		if Some(parameters.next().ok_or_else(invalid)?.index())
			!= usize::try_from(symbol.index()).ok()
		{
			return Err(invalid());
		}
	}
	if parameters.next().is_some() {
		return Err(invalid());
	}
	Ok(binding.routine)
}
