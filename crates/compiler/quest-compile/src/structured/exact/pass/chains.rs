//! Delete inverse endpoints only along an exclusive acyclic chain of jumps.
//! The endpoints remain separate block-local edits even when reported together.
use super::super::{Budget, pass::reaches_block};
use super::{Block, Error, Part, Plan, Result, StructuredQuantumRewrite, affine};
use quest_language::ssa::{BlockId, Terminator};
use std::collections::{BTreeMap, BTreeSet};

type Location = (BlockId, usize);
type Chains = BTreeMap<Location, Location>;

impl Part {
	const fn visible(&self) -> bool {
		!matches!(self, Self::Gates { gates, .. } if gates.is_empty())
	}
}

fn endpoint<R: Eq, M>(
	blocks: &[Block<R, M>],
	plans: &[Plan],
	start: &Block<R, M>,
	budget: &mut Budget,
) -> Result<Option<(usize, usize, usize)>> {
	let Some(Terminator::Jump(edge)) = &start.terminator else {
		return Ok(None);
	};
	let parts = &plans.get(start.id.index()).ok_or(Error::InvalidId)?.parts;
	budget.charge(parts.len())?;
	let Some((first, Part::Gates { gates, .. })) = parts
		.iter()
		.enumerate()
		.rev()
		.find(|(_, part)| part.visible() && !matches!(part, Part::Constant))
	else {
		return Ok(None);
	};
	let left = gates.last().ok_or(Error::InvalidId)?;
	let mut previous = start.id;
	let mut next = edge.target;
	let mut seen = BTreeSet::new();
	loop {
		budget.charge(1)?;
		if !seen.insert(next) || reaches_block(blocks, next, start.id, budget)? {
			return Ok(None);
		}
		let block = blocks.get(next.index()).ok_or(Error::InvalidId)?;
		if block.region != start.region || block.predecessors.as_slice() != [previous] {
			return Ok(None);
		}
		let parts = &plans.get(next.index()).ok_or(Error::InvalidId)?.parts;
		budget.charge(parts.len())?;
		if let Some((index, part)) = parts.iter().enumerate().find(|(_, part)| part.visible()) {
			let Part::Gates { gates, .. } = part else {
				return Ok(None);
			};
			let right = gates.first().ok_or(Error::InvalidId)?;
			return Ok(affine::inverses(left, right).then_some((first, next.index(), index)));
		}
		if block.arguments.len() != 1 {
			return Ok(None);
		}
		let Some(Terminator::Jump(edge)) = &block.terminator else {
			return Ok(None);
		};
		previous = block.id;
		next = edge.target;
	}
}

impl Plan {
	fn delete(&mut self, index: usize, first: bool) -> Result<Location> {
		let Some(Part::Gates { positions, gates }) = self.parts.get_mut(index) else {
			return Err(Error::InvalidId.into());
		};
		if gates.is_empty() {
			return Err(Error::InvalidId.into());
		}
		if first {
			gates.remove(0);
		} else {
			gates.pop();
		}
		Ok((self.block.id(), *positions.first().ok_or(Error::InvalidId)?))
	}
}

pub(super) fn cancel<R: Eq, M>(
	blocks: &[Block<R, M>],
	mut plans: Vec<Plan>,
	budget: &mut Budget,
) -> Result<(Vec<Plan>, Chains)> {
	let mut chains = Chains::new();
	for start in blocks {
		let Some((left, end, right)) = endpoint(blocks, &plans, start, budget)? else {
			continue;
		};
		budget.charge(4)?;
		let from = plans
			.get_mut(start.id.index())
			.ok_or(Error::InvalidId)?
			.delete(left, false)?;
		let to = plans
			.get_mut(end)
			.ok_or(Error::InvalidId)?
			.delete(right, true)?;
		chains.insert(from, to);
	}
	Ok((plans, chains))
}

// A shortened local window can contribute one endpoint to each of two
// cancellations. Join its provenance once, using only final published IDs.
pub(super) fn combine(
	chains: &Chains,
	rewrites: Vec<StructuredQuantumRewrite>,
) -> Result<Vec<StructuredQuantumRewrite>> {
	if chains.is_empty() {
		return Ok(rewrites);
	}
	let mut edits = BTreeMap::new();
	for edit in rewrites {
		let first = edit.inputs.first().ok_or(Error::InvalidId)?;
		edits.insert((first.block, first.instruction), edit);
	}
	let incoming = chains.values().copied().collect::<BTreeSet<_>>();
	let heads = edits
		.keys()
		.filter(|key| !incoming.contains(*key))
		.copied()
		.collect::<Vec<_>>();
	let mut reports = Vec::with_capacity(heads.len());
	for head in heads {
		let mut change = edits.remove(&head).ok_or(Error::InvalidId)?;
		let mut key = head;
		while let Some(&next) = chains.get(&key) {
			let following = edits.remove(&next).ok_or(Error::InvalidId)?;
			change.inputs.extend(following.inputs);
			change.outputs.extend(following.outputs);
			key = next;
		}
		reports.push(change);
	}
	if !edits.is_empty() {
		return Err(Error::InvalidId.into());
	}
	Ok(reports)
}
