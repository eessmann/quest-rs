//! PROTOTYPE, throwaway. Breaks a program in ways a buggy pass might.
use super::ir::{LOp, LProgram, LTerm, LTy, Lv};
use super::schedule::Rng;

pub const KINDS: [&str; 9] = [
	"use a stale or foreign qubit",
	"drop an instruction",
	"run an instruction twice",
	"swap two qubits on a block edge",
	"return two qubits swapped",
	"put qubits back in each other's slots",
	"take the wrong element",
	"remove an order token",
	"send one arm the other's qubits",
];

pub fn mutate(program: &LProgram, kind: usize, rng: &mut Rng) -> Option<LProgram> {
	let mut p = program.clone();
	let ids = p.blocks.iter().enumerate().filter(|b| b.1.is_some()).map(|b| b.0).collect::<Vec<_>>();
	let n = ids[rng.below(ids.len())];
	let qubits = {
		let b = p.blocks[n].as_ref()?;
		b.linear.iter().chain(b.instructions.iter().flat_map(|i| &i.results))
			.filter(|a| a.ty == LTy::Qubit).map(|a| a.value).collect::<Vec<_>>()
	};
	let b = p.blocks[n].as_mut()?;
	let len = b.instructions.len();
	let swap = |list: &mut Vec<Lv>, rng: &mut Rng| {
		let q = (0..list.len()).filter(|k| qubits.contains(&list[*k])).collect::<Vec<_>>();
		if q.len() < 2 { return None; }
		let (x, y) = (q[rng.below(q.len())], q[rng.below(q.len())]);
		if x == y { return None; }
		list.swap(x, y);
		Some(())
	};
	match kind {
		0 => {
			if qubits.len() < 2 || len == 0 { return None; }
			let i = &mut b.instructions[rng.below(len)];
			let new = qubits[rng.below(qubits.len())];
			let slot = match &mut i.op {
				LOp::Gate { operands, .. } => { let k = rng.below(operands.len()); operands[k].first_mut()? }
				LOp::Measure { operand, .. } | LOp::Reset { operand } => operand.first_mut()?,
				LOp::Put { qubits, .. } => qubits.first_mut()?,
				LOp::PutStatic { elements, .. } => &mut elements.first_mut()?.1,
				_ => return None,
			};
			if *slot == new || !qubits.contains(slot) { return None; }
			*slot = new;
		}
		1 => {
			if len == 0 { return None; }
			let k = rng.below(len);
			if b.instructions[k].uses().is_empty() { return None; }
			b.instructions.remove(k);
		}
		2 => {
			if len == 0 { return None; }
			let k = rng.below(len);
			if b.instructions[k].uses().is_empty() { return None; }
			let i = b.instructions[k].clone();
			b.instructions.insert(k, i);
		}
		3 => match &mut b.term {
			LTerm::Jump(e) => swap(&mut e.linear, rng)?,
			LTerm::Branch { then_edge, .. } => swap(&mut then_edge.linear, rng)?,
			LTerm::Exit { linear, .. } => swap(linear, rng)?,
		},
		4 => {
			if len == 0 { return None; }
			let i = &mut b.instructions[rng.below(len)];
			let q = (0..i.results.len()).filter(|k| i.results[*k].ty == LTy::Qubit).collect::<Vec<_>>();
			if q.len() < 2 { return None; }
			// The pass believes the first result is the second qubit, and the reverse.
			let (x, y) = (i.results[q[0]].value, i.results[q[1]].value);
			i.results[q[0]].value = y;
			i.results[q[1]].value = x;
		}
		5 => {
			let k = (0..len).find(|k| match &b.instructions[*k].op {
				LOp::Put { qubits, .. } => qubits.len() > 1,
				LOp::PutStatic { elements, .. } => elements.len() > 1,
				_ => false,
			})?;
			match &mut b.instructions[k].op {
				LOp::Put { qubits, .. } => qubits.swap(0, 1),
				LOp::PutStatic { elements, .. } => {
					let q = elements[0].1;
					elements[0].1 = elements[1].1;
					elements[1].1 = q;
				}
				_ => return None,
			}
		}
		6 => {
			let k = (0..len).filter(|k| matches!(b.instructions[*k].op, LOp::TakeStatic { .. })).collect::<Vec<_>>();
			if k.is_empty() { return None; }
			let LOp::TakeStatic { indices, .. } = &mut b.instructions[k[rng.below(k.len())]].op else { return None };
			indices[0] = (indices[0] + 1 + rng.below(3)) % 7;
		}
		7 => {
			let k = (0..len).filter(|k| b.instructions[*k].order.is_some()).collect::<Vec<_>>();
			if k.is_empty() { return None; }
			let k = k[rng.below(k.len())];
			let (before, after) = b.instructions[k].order.take()?;
			// Join the chain up again, so only the missing token is wrong.
			for i in &mut b.instructions[k..] {
				if let Some(o) = &mut i.order { if o.0 == after { o.0 = before; } }
			}
			let fix = |l: &mut Vec<Lv>| l.iter_mut().filter(|v| **v == after).for_each(|v| *v = before);
			match &mut b.term {
				LTerm::Jump(e) => fix(&mut e.linear),
				LTerm::Branch { then_edge, else_edge, .. } => { fix(&mut then_edge.linear); fix(&mut else_edge.linear); }
				LTerm::Exit { linear, .. } => fix(linear),
			}
		}
		_ => {
			let LTerm::Branch { then_edge, .. } = &mut b.term else { return None };
			if then_edge.linear.len() < 2 { return None; }
			let last = then_edge.linear.len() - 1;
			then_edge.linear[last] = then_edge.linear[0];
		}
	}
	Some(p)
}
