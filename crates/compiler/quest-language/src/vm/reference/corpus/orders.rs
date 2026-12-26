//! Seeded topological walks of the instructions of each verified block.
//! The verifier still decides whether the resulting program is legal.

use crate::{
	semantic::CompileLimits,
	ssa::{
		Type,
		linear::{Instruction, InstructionKind as K, VerifiedProgram},
	},
};
use googletest::{Result, prelude::*};
use proptest::{
	prelude::RngExt as _,
	test_runner::{RngAlgorithm, TestRng},
};
use std::collections::BTreeMap;

#[derive(Clone, Default)]
struct Node {
	pending: usize,
	users: Vec<usize>,
}

fn dependencies(items: &[Instruction]) -> Result<Vec<Node>> {
	let mut nodes = vec![Node::default(); items.len()];
	let mut values = BTreeMap::new();
	let mut linear = BTreeMap::new();
	let mut reads = Vec::new();
	let mut previous_call = None;
	let mut boundaries = Vec::new();

	for (index, item) in items.iter().enumerate() {
		// Definitions outside this block already dominate it. Classical operands
		// include memory, and linear uses include the order token.
		let mut prior = item
			.kind
			.operands()
			.iter()
			.filter_map(|id| values.get(id).copied())
			.chain(item.linear_uses().filter_map(|id| linear.get(&id).copied()))
			.collect::<Vec<usize>>();
		values.extend(item.results.iter().map(|value| (value.id, index)));
		linear.extend(item.linear_definitions().map(|id| (id, index)));

		// Loads sharing a version can trade places. All must finish before
		// an instruction replaces that version, even for disjoint slots.
		if item.kind.memory().is_some() {
			if item.results.last().is_some_and(|v| v.ty == Type::Memory) {
				prior.append(&mut reads);
			} else {
				reads.push(index);
			}
		}

		// Keep calls in sequence and each take and put between the same calls.
		// Otherwise an unrelated register could be partly out during a call.
		match item.kind {
			K::Call { .. } => {
				prior.extend(previous_call.replace(index));
				prior.append(&mut boundaries);
			}
			K::Take { .. } | K::Put | K::CheckedTake { .. } | K::PutHeld => {
				prior.extend(previous_call);
				boundaries.push(index);
			}
			_ => {}
		}
		nodes.get_mut(index).or_fail()?.pending = prior.len();
		for parent in prior {
			nodes.get_mut(parent).or_fail()?.users.push(index);
		}
	}
	Ok(nodes)
}

fn permutation(items: &[Instruction], rng: &mut TestRng) -> Result<Vec<usize>> {
	let mut nodes = dependencies(items)?;
	let mut ready = nodes
		.iter()
		.enumerate()
		.filter_map(|(index, node)| (node.pending == 0).then_some(index))
		.collect::<Vec<_>>();
	let mut order = Vec::with_capacity(nodes.len());
	let mut changed = false;
	while !ready.is_empty() {
		// At the first fork require an actual change. All later draws may
		// choose any ready instruction, including the original next one.
		let pick = if !changed && ready.len() > 1 {
			let last = ready.len().checked_sub(1).or_fail()?;
			let choice = rng.random_range(0..last);
			if ready.get(choice) == Some(&order.len()) {
				last
			} else {
				choice
			}
		} else {
			rng.random_range(0..ready.len())
		};
		let index = ready.swap_remove(pick);
		changed |= index != order.len();
		order.push(index);
		for user in std::mem::take(&mut nodes.get_mut(index).or_fail()?.users) {
			let node = nodes.get_mut(user).or_fail()?;
			node.pending = node.pending.checked_sub(1).or_fail()?;
			if node.pending == 0 {
				ready.push(user);
			}
		}
	}
	verify_eq!(order.len(), items.len())?;
	Ok(order)
}

#[derive(Debug)]
pub(super) struct Walk {
	seed: u8,
	// Only changed blocks. Each entry lists original ordinals in replay order.
	blocks: Vec<(usize, Vec<usize>)>,
	pub gate_change: bool,
}

impl Walk {
	pub(super) fn verify(&self, original: &VerifiedProgram) -> Result<VerifiedProgram> {
		let mut candidate = original.program().clone();
		for (index, order) in &self.blocks {
			let block = candidate.blocks.get_mut(*index).or_fail()?;
			block.instructions = order
				.iter()
				.map(|&i| block.instructions.get(i).cloned().or_fail())
				.collect::<Result<_>>()?;
		}
		candidate
			.verify(CompileLimits::default())
			.or_fail()
			.with_failure_message(|| format!("illegal order seed {} {self:?}", self.seed))
	}
}

pub(super) fn walks(program: &VerifiedProgram) -> Result<Vec<Walk>> {
	let mut walks = Vec::new();
	for seed in [18, 180] {
		let mut rng = TestRng::from_seed(RngAlgorithm::ChaCha, &[seed; 32]);
		let mut blocks = Vec::new();
		let mut gate_change = false;
		for block in program.blocks() {
			let items = &block.instructions;
			if items.len() < 2 {
				continue;
			}
			let order = permutation(items, &mut rng)?;
			if order.is_sorted() {
				continue;
			}
			gate_change |= !order
				.iter()
				.filter(|&&i| {
					items
						.get(i)
						.is_some_and(|item| matches!(item.kind, K::Gate { .. }))
				})
				.is_sorted();
			blocks.push((block.id.index(), order));
		}
		if !blocks.is_empty() && walks.iter().all(|w: &Walk| w.blocks != blocks) {
			walks.push(Walk {
				seed,
				blocks,
				gate_change,
			});
		}
	}
	Ok(walks)
}
