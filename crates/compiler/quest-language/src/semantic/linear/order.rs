//! Sequence sampling and possible classical failures, including in callees.
use super::{K, LinearType, SemanticError, Values};
use crate::ssa::{GateModifier, Order, Program, RegionId, Terminator, Type};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Callers<R> = BTreeMap<R, Vec<R>>;

fn ordered<R: super::Destination>(kind: &super::Kind<R>, numerical: &BTreeSet<R>) -> bool {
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
					&& R::checks(modifiers)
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

fn calling<R: Ord + Copy>(callers: &Callers<R>, mut effects: BTreeSet<R>) -> BTreeSet<R> {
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
		self.order(
			&mut program.blocks,
			Callers::<RegionId>::new(),
			program
				.regions
				.iter()
				.filter(|r| r.oracle.is_some())
				.map(|r| r.id)
				.collect(),
			|id| {
				program
					.regions
					.get(id.index())
					.is_some_and(|r| r.result != Type::Void)
			},
		)
	}

	pub(super) fn order<R: super::Destination>(
		&mut self,
		blocks: &mut [super::Block<R>],
		mut callers: Callers<R>,
		oracles: BTreeSet<R>,
		returns: impl Fn(R) -> bool,
	) -> Result<(), SemanticError> {
		for block in &*blocks {
			for op in &block.instructions {
				if let K::Call { region, .. } = op.kind {
					callers.entry(region).or_default().push(block.region);
				}
			}
		}
		let numerical = calling(&callers, oracles);
		let effects = calling(
			&callers,
			blocks
				.iter()
				.filter(|block| {
					block
						.instructions
						.iter()
						.any(|op| ordered(&op.kind, &numerical))
						// An explicit end supplies no value. A typed caller
						// fails when it tries to bind the missing result.
						|| (matches!(block.terminator, Some(Terminator::End { .. }))
							&& returns(block.region))
				})
				.map(|block| block.region)
				.collect(),
		);
		for block in blocks {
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
