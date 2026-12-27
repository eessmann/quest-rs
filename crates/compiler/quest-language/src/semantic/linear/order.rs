//! Sequence sampling and possible classical failures, including in callees.
use super::{K, LinearType, SemanticError, Values};
use crate::ssa::{GateModifier, Order, Program, RegionId, Terminator, Type};
use std::collections::{BTreeMap, BTreeSet};

type Callers = BTreeMap<RegionId, Vec<RegionId>>;

fn ordered(kind: &K, numerical: &BTreeSet<RegionId>) -> bool {
	match kind {
		K::Constant(_)
		| K::Array { .. }
		| K::Allocate { .. }
		| K::Gate { .. }
		| K::Payload { .. }
		| K::Barrier { .. }
		| K::Take { .. }
		| K::Put
		| K::PutHeld => false,
		K::Load { place, .. } => !place.indices.is_empty(),
		// Executing an exact inverse (including any negative power)
		// of a buffered numerical oracle is a capability failure.
		K::Call {
			memory,
			region,
			modifiers,
			..
		} => {
			memory.is_some()
				|| (numerical.contains(region)
					&& modifiers
						.iter()
						.any(|m| matches!(m, GateModifier::Inverse | GateModifier::Power(_))))
		}
		K::CheckedTake { .. }
		| K::Measure
		| K::Reset
		| K::Unary { .. }
		| K::Binary { .. }
		| K::Cast { .. }
		| K::GateParameter { .. }
		| K::Builtin { .. }
		| K::Index { .. }
		| K::Capture { .. }
		| K::RangeAdvance { .. }
		| K::Assert { .. }
		| K::Input { .. }
		| K::AllocateArray { .. }
		| K::Store { .. } => true,
	}
}

fn calling(callers: &Callers, mut effects: BTreeSet<RegionId>) -> BTreeSet<RegionId> {
	let mut work = effects.iter().copied().collect::<Vec<_>>();
	while let Some(region) = work.pop() {
		for &caller in callers.get(&region).into_iter().flatten() {
			if effects.insert(caller) {
				work.push(caller);
			}
		}
	}
	effects
}

impl Values {
	pub(super) fn thread_order(&mut self, program: &mut Program) -> Result<(), SemanticError> {
		let mut callers = Callers::new();
		for block in &program.blocks {
			for op in &block.instructions {
				if let K::Call { region, .. } = op.kind {
					callers.entry(region).or_default().push(block.region);
				}
			}
		}
		let numerical = calling(
			&callers,
			program
				.regions
				.iter()
				.filter(|r| r.oracle.is_some())
				.map(|r| r.id)
				.collect(),
		);
		let effects = calling(
			&callers,
			program
				.blocks
				.iter()
				.filter(|block| {
					block
						.instructions
						.iter()
						.any(|op| ordered(&op.kind, &numerical))
						// An explicit end supplies no value. A typed caller
						// fails when it tries to bind the missing result.
						|| (matches!(block.terminator, Some(Terminator::End { .. }))
							&& program.regions.get(block.region.index()).is_some_and(|r| r.result != Type::Void))
				})
				.map(|block| block.region)
				.collect(),
		);
		for block in &mut program.blocks {
			let argument = self.define(LinearType::Order)?;
			let mut input = argument.id;
			block.linear_arguments.push(argument);
			for op in &mut block.instructions {
				if ordered(&op.kind, &numerical)
					|| matches!(op.kind, K::Call{region,..} if effects.contains(&region))
				{
					let output = self.define(LinearType::Order)?.id;
					op.order = Some(Order { input, output });
					input = output;
				}
			}
			block.linear_outputs.push(input);
		}
		Ok(())
	}
}
