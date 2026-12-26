//! Keep deferred storage checks in the executable. Making an index literal,
//! even indirectly through arithmetic, can instead cause a static rejection.
use quest_language::ssa::{
	ValueId,
	linear::{InstructionKind as K, Program},
};
use std::collections::{BTreeMap, BTreeSet};

// The verifier can resolve literal operands through unary, binary and cast
// expressions. Definitions need not be in block or numeric ID order.
pub fn dependencies(program: &Program, mut protected: BTreeSet<ValueId>) -> BTreeSet<ValueId> {
	if protected.is_empty() {
		return protected;
	}
	let definitions = program
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.filter_map(|item| {
			if matches!(
				item.kind,
				K::Unary { .. } | K::Binary { .. } | K::Cast { .. }
			) {
				Some((item.results.first()?.id, &item.kind))
			} else {
				None
			}
		})
		.collect::<BTreeMap<_, _>>();
	let mut pending = protected.iter().copied().collect::<Vec<_>>();
	while let Some(id) = pending.pop() {
		if let Some(kind) = definitions.get(&id) {
			for value in kind.operands() {
				if protected.insert(value) {
					pending.push(value);
				}
			}
		}
	}
	protected
}
