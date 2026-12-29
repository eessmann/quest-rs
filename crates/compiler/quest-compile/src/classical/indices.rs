//! Keep deferred storage checks in the executable. Making an index literal,
//! even indirectly through arithmetic, can instead cause a static rejection.
use quest_language::ssa::{Block, InstructionKind as K, ValueId};
use std::collections::{BTreeMap, BTreeSet};

// The verifier can resolve literal operands through unary, binary and cast
// expressions. Definitions need not be in block or numeric ID order.
pub fn dependencies<R, M>(
	blocks: &[Block<R, M>],
	mut protected: BTreeSet<ValueId>,
) -> BTreeSet<ValueId> {
	if protected.is_empty() {
		return protected;
	}
	let definitions = blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.filter_map(|item| {
			let inputs = match item.kind {
				K::Unary { value, .. } | K::Cast { value, .. } => [Some(value), None],
				K::Binary { left, right, .. } => [Some(left), Some(right)],
				_ => return None,
			};
			Some((item.results.first()?.id, inputs))
		})
		.collect::<BTreeMap<_, _>>();
	let mut pending = protected.iter().copied().collect::<Vec<_>>();
	while let Some(id) = pending.pop() {
		if let Some(inputs) = definitions.get(&id) {
			for &value in inputs.iter().flatten() {
				if protected.insert(value) {
					pending.push(value);
				}
			}
		}
	}
	protected
}
