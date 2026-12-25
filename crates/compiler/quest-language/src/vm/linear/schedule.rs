//! PROTOTYPE, throwaway. What the linear form says may move, and how deep it is.
use super::ir::{LBlock, LCallArg, LInst, LOp, LProgram, Lv};
use crate::ssa::{self, QuantumFlow, VerifiedProgram};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub struct Rng(pub u64);
impl Rng {
	pub fn next(&mut self) -> u64 {
		self.0 ^= self.0 << 13;
		self.0 ^= self.0 >> 7;
		self.0 ^= self.0 << 17;
		self.0
	}
	pub fn below(&mut self, n: usize) -> usize {
		(self.next() >> 11) as usize % n.max(1)
	}
	pub fn unit(&mut self) -> f64 {
		(self.next() >> 11) as f64 / (1u64 << 53) as f64
	}
}

/// Every order the values allow, one picked at random: definitions before uses, and
/// classical storage in order. `keep_order` false ignores the order token.
pub fn shuffle(program: &LProgram, rng: &mut Rng, keep_order: bool) -> LProgram {
	let mut result = program.clone();
	for block in result.blocks.iter_mut().flatten() {
		let n = block.instructions.len();
		let mut linear = HashMap::new();
		let mut classical = HashMap::new();
		let mut storage = None;
		let mut waiting = vec![0usize; n];
		let mut next = vec![vec![]; n];
		for (k, i) in block.instructions.iter().enumerate() {
			let mut before = BTreeSet::new();
			for u in i.uses() {
				if keep_order || i.order.is_none_or(|o| o.0 != u) {
					before.extend(linear.get(&u).copied());
				}
			}
			for u in i.classical_uses() {
				before.extend(classical.get(&u).copied());
			}
			if i.touches_storage() {
				before.extend(storage.replace(k));
			}
			waiting[k] = before.len();
			for b in before {
				next[b].push(k);
			}
			for r in i.results.iter().map(|r| r.value).chain(i.order.map(|o| o.1)) {
				linear.insert(r, k);
			}
			for d in i.classical_defs() {
				classical.insert(d, k);
			}
		}
		let mut ready = (0..n).filter(|k| waiting[*k] == 0).collect::<Vec<_>>();
		let mut out = vec![];
		while !ready.is_empty() {
			let k = ready.swap_remove(rng.below(ready.len()));
			out.push(block.instructions[k].clone());
			for m in &next[k] {
				waiting[*m] -= 1;
				if waiting[*m] == 0 {
					ready.push(*m);
				}
			}
		}
		assert_eq!(out.len(), n, "cyclic block");
		block.instructions = out;
	}
	result
}

/// Without the order token the linear chain is broken, so re-thread it for the runner.
pub fn rethread(program: &mut LProgram) {
	for block in program.blocks.iter_mut().flatten() {
		let mut current = block
			.linear
			.iter()
			.find(|a| a.ty == super::ir::LTy::Order)
			.map(|a| a.value);
		for i in &mut block.instructions {
			if let Some((before, after)) = &mut i.order {
				*before = current.unwrap();
				*after = program.next;
				program.next += 1;
				current = Some(*after);
			}
		}
		let Some(last) = current else { continue };
		let fix = |list: &mut Vec<Lv>| *list.last_mut().unwrap() = last;
		match &mut block.term {
			super::ir::LTerm::Jump(e) => fix(&mut e.linear),
			super::ir::LTerm::Branch { then_edge, else_edge, .. } => {
				fix(&mut then_edge.linear);
				fix(&mut else_edge.linear);
			}
			super::ir::LTerm::Exit { linear, .. } => fix(linear),
		}
	}
}

/// Longest chain of quantum work in one block, following linear values only.
/// Take, put and barriers cost nothing; the order token is not followed.
pub fn depth(block: &LBlock) -> usize {
	let mut at: HashMap<Lv, usize> = HashMap::new();
	let mut most = 0;
	for i in &block.instructions {
		let get = |v: &Lv| at.get(v).copied().unwrap_or(0);
		let weight = usize::from(i.is_quantum_work());
		let results = i.results.iter().map(|r| r.value).collect::<Vec<_>>();
		if let LOp::Gate { operands, .. } = &i.op {
			// Lanes of a broadcast touch different qubits.
			let lanes = operands.iter().map(Vec::len).max().unwrap_or(1);
			let shared = operands
				.iter()
				.filter(|b| b.len() == 1)
				.flatten()
				.map(get)
				.max()
				.unwrap_or(0);
			let scalar_shared = lanes > 1 && operands.iter().any(|b| b.len() == 1);
			let mut lane_depth = vec![];
			let mut chain = shared;
			for l in 0..lanes {
				let own = operands.iter().filter(|b| b.len() > 1).map(|b| get(&b[l])).max();
				let d = if scalar_shared { chain.max(own.unwrap_or(0)) } else { own.unwrap_or(0).max(shared) } + 1;
				chain = d;
				lane_depth.push(d);
			}
			let mut r = results.iter();
			for b in operands {
				for l in 0..b.len() {
					let d = if b.len() == 1 { *lane_depth.last().unwrap() } else { lane_depth[l] };
					at.insert(*r.next().unwrap(), d);
					most = most.max(d);
				}
			}
			continue;
		}
		let elementwise = matches!(i.op, LOp::Measure { .. } | LOp::Reset { .. } | LOp::TakeStatic { .. });
		if elementwise && !matches!(i.op, LOp::TakeStatic { .. }) {
			let depths = i.uses().iter().map(|u| get(u) + weight).collect::<Vec<_>>();
			for (d, r) in depths.into_iter().zip(&results) {
				at.insert(*r, d);
				most = most.max(d);
			}
			continue;
		}
		let order = i.order.map(|o| o.0);
		let d = i.uses().iter().filter(|u| Some(**u) != order).map(get).max().unwrap_or(0) + weight;
		most = most.max(d);
		for r in results {
			at.insert(r, d);
		}
	}
	most
}

/// Today's per-block graph, which works on whole registers.
pub fn depth_by_register(block: &ssa::Block) -> usize {
	let mut at: HashMap<usize, usize> = HashMap::new();
	let mut most = 0;
	for node in block.quantum_dag().nodes {
		let barrier =
			matches!(block.instructions[node.instruction].kind, ssa::InstructionKind::Barrier { .. });
		let d = node.predecessors.iter().map(|p| at[p]).max().unwrap_or(0) + usize::from(!barrier);
		at.insert(node.instruction, d);
		most = most.max(d);
	}
	most
}

/// Today's `QuantumFlow`, which tracks elements with constant indices.
pub fn depth_by_flow(program: &VerifiedProgram, flow: &QuantumFlow, block: &ssa::Block) -> usize {
	let handle = program.block_handle(block.id).unwrap();
	let mut at: BTreeMap<ssa::QuantumVersion, usize> = BTreeMap::new();
	let mut most = 0;
	for (n, i) in block.instructions.iter().enumerate() {
		let Some(event) = flow.event(handle, n) else { continue };
		let barrier = matches!(i.kind, ssa::InstructionKind::Barrier { .. });
		let d = event.inputs.iter().filter_map(|v| at.get(v)).max().copied().unwrap_or(0)
			+ usize::from(!barrier);
		for o in &event.outputs {
			at.insert(*o, d);
		}
		most = most.max(d);
	}
	most
}
