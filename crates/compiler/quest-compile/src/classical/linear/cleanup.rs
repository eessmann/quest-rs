use super::{Block, Budget, Flow, Kind, SemanticError, rewrite, scalar_equal};
use quest_language::ssa::{InstructionKind as K, ValueId};
use quest_language::{
	classical::ScalarType,
	ssa::{Effect, Type},
	syntax::{BinaryOperator as B, UnaryOperator as U},
};
use std::collections::{BTreeMap, BTreeSet};
const fn eligible<R: Flow>(kind: &Kind<R>) -> bool {
	matches!(
		kind,
		K::Constant(_)
			| K::Unary { .. }
			| K::Binary { .. }
			| K::Cast { .. }
			| K::GateParameter { .. }
			| K::Builtin { .. }
	)
}
fn same<R: Flow>(left: &Kind<R>, right: &Kind<R>) -> bool {
	match (left, right) {
		(K::Constant(left), K::Constant(right)) => scalar_equal(*left, *right),
		_ => left == right,
	}
}
pub(super) fn common_expressions<R: Flow>(
	blocks: &mut [Block<R>],
	cfg: impl Fn(R) -> bool,
	protected: &BTreeSet<ValueId>,
	budget: &mut Budget,
) -> Result<usize, SemanticError> {
	let mut removed = 0usize;
	let mut replacements = BTreeMap::new();
	for block in blocks.iter_mut().filter(|b| cfg(b.region)) {
		let mut available = Vec::<(Kind<R>, ValueId)>::new();
		let mut retained = Vec::new();
		for mut item in std::mem::take(&mut block.instructions) {
			budget.tick()?;
			rewrite::instruction(&mut item.kind, &replacements, budget)?;

			if eligible(&item.kind)
				&& let [result] = item.results.as_slice()
				&& (matches!(item.kind, K::Constant(_)) || !protected.contains(&result.id))
			{
				let mut found = None;
				for (kind, value) in &available {
					budget.tick()?;
					if same(kind, &item.kind) {
						found = Some(*value);
						break;
					}
				}
				if let Some(value) = found {
					replacements.insert(result.id, value);
					removed = removed.saturating_add(1);
					continue;
				}
				available.push((item.kind.clone(), result.id));
			}
			retained.push(item);
		}
		block.instructions = retained;
	}
	// Block-local reuse is dominated; this final rewrite updates uses in successor blocks.
	for block in blocks.iter_mut().filter(|b| cfg(b.region)) {
		for item in &mut block.instructions {
			budget.tick()?;
			rewrite::instruction(&mut item.kind, &replacements, budget)?;
		}
		if let Some(term) = &mut block.terminator {
			rewrite::terminator(term, &replacements);
		}
	}
	Ok(removed)
}
fn nontrapping<R: Flow>(kind: &Kind<R>, types: &BTreeMap<ValueId, Type>) -> bool {
	let boolean = |id: &ValueId| types.get(id) == Some(&Type::Scalar(ScalarType::Bool));
	match kind {
		K::Constant(_) | K::GateParameter { .. } => true,
		K::Unary {
			operator: U::Not,
			value,
		} => boolean(value),
		K::Binary {
			operator: B::And | B::Or | B::Equal | B::NotEqual,
			left,
			right,
		} => boolean(left) && boolean(right),
		K::Cast { value, ty } => types.get(value) == Some(&Type::Scalar(*ty)),
		_ => false,
	}
}
pub(super) fn dead_instructions<R: Flow>(
	blocks: &mut [Block<R>],
	cfg: impl Fn(R) -> bool,
	budget: &mut Budget,
) -> Result<usize, SemanticError> {
	let mut removed = 0usize;
	let mut definitions = BTreeMap::new();
	let mut types = BTreeMap::new();
	for (block_index, block) in blocks.iter().enumerate().filter(|(_, b)| cfg(b.region)) {
		for value in &block.arguments {
			types.insert(value.id, value.ty.clone());
		}
		for (index, item) in block.instructions.iter().enumerate() {
			budget.tick()?;
			for result in &item.results {
				definitions.insert(result.id, (block_index, index));
				types.insert(result.id, result.ty.clone());
			}
		}
	}
	let mut pending = Vec::new();
	let mut live = BTreeSet::new();
	for (block_index, block) in blocks.iter().enumerate().filter(|(_, b)| cfg(b.region)) {
		if let Some(term) = &block.terminator {
			pending.extend(term.operands());
		}
		for (index, item) in block.instructions.iter().enumerate() {
			budget.tick()?;
			if item.kind.effect() != Effect::Pure || !nontrapping(&item.kind, &types) {
				live.insert((block_index, index));
				pending.extend(R::operands(&item.kind));
			}
		}
	}
	let mut seen = BTreeSet::new();
	while let Some(value) = pending.pop() {
		budget.tick()?;
		if !seen.insert(value) {
			continue;
		}
		if let Some(&(block_index, index)) = definitions.get(&value)
			&& live.insert((block_index, index))
		{
			let item = blocks
				.get(block_index)
				.and_then(|block| block.instructions.get(index))
				.ok_or_else(|| SemanticError::invalid("dead analysis definition missing"))?;
			pending.extend(R::operands(&item.kind));
		}
	}
	for (block_index, block) in blocks.iter_mut().enumerate().filter(|(_, b)| cfg(b.region)) {
		let mut index = 0usize;
		block.instructions.retain(|_| {
			let keep = live.contains(&(block_index, index));
			index = index.saturating_add(1);
			if !keep {
				removed = removed.saturating_add(1);
			}
			keep
		});
	}
	Ok(removed)
}
