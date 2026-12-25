//! PROTOTYPE, throwaway. Checks the linear form without looking at how it was made.
//!
//! One pass: a linear value is defined once, and used exactly once in its own block
//! (or once on each outgoing edge). Types say which elements of a register are out.
//! Homes say where a qubit belongs, so nothing is silently swapped.
use super::ir::{Home, Index, LArg, LCallArg, LInst, LOp, LProgram, LRegion, LTerm, LTy, Lv};
use super::facts::Facts;
use std::collections::BTreeSet;

type Check<T = ()> = Result<T, String>;

struct Def<'a> {
	block: usize,
	used: u8,
	ty: &'a LTy,
	home: Home,
}
struct Verifier<'a> {
	program: &'a LProgram,
	defs: Vec<Option<Def<'a>>>,
	allocated: BTreeSet<crate::ssa::SlotId>,
}

pub fn verify(program: &LProgram, facts: Option<&Facts<'_>>) -> Check {
	let mut v = Verifier {
		program,
		defs: (0..program.next).map(|_| None).collect(),
		allocated: BTreeSet::new(),
	};
	for (n, block) in program.blocks.iter().enumerate() {
		let Some(block) = block else { continue };
		let region = &program.regions[block.region.index()];
		for a in &block.linear {
			if !a.ty.crosses() {
				return Err("an open register crosses into a block".into());
			}
			v.define(a, n)?;
		}
		if block.id == region.entry {
			signature(block.linear.iter().map(|a| (&a.ty, a.home)), region, true)?;
		}
		let mut live = block.linear.len();
		for i in &block.instructions {
			let uses = i.uses();
			for u in &uses {
				v.consume(*u, n)?;
			}
			live -= uses.len();
			if let Some(facts) = facts {
				v.ordered(i, facts)?;
			}
			v.instruction(i, region, n)?;
			live += i.results.len() + usize::from(i.order.is_some());
		}
		match &block.term {
			LTerm::Jump(e) => {
				for u in &e.linear {
					v.consume(*u, n)?;
				}
				live -= e.linear.len();
				v.edge(e)?;
			}
			LTerm::Branch { then_edge, else_edge, .. } => {
				for u in &then_edge.linear {
					v.consume(*u, n)?;
				}
				for u in &else_edge.linear {
					let d = v.defs[*u].as_mut().ok_or("undefined linear value")?;
					if d.block != n || d.used != 1 || !then_edge.linear.contains(u) {
						return Err("the two arms disagree about a linear value".into());
					}
					d.used = 2;
				}
				if then_edge.linear.len() != else_edge.linear.len() {
					return Err("one arm drops a linear value".into());
				}
				live -= then_edge.linear.len();
				v.edge(then_edge)?;
				v.edge(else_edge)?;
			}
			LTerm::Exit { linear, .. } => {
				for u in linear {
					v.consume(*u, n)?;
				}
				live -= linear.len();
				let given = linear.iter().map(|u| v.of(*u));
				signature(given, region, block.region != program.entry)?;
			}
		}
		if live != 0 {
			return Err("a linear value is dropped".into());
		}
	}
	Ok(())
}

/// The values at a region's boundary: its registers whole and in place, then order.
fn signature<'a>(
	given: impl Iterator<Item = (&'a LTy, Home)>,
	region: &LRegion,
	exact: bool,
) -> Check {
	let mut whole = vec![];
	let mut order = false;
	let mut last: Option<(crate::ssa::SlotId, usize)> = None;
	for (ty, home) in given {
		if order || !ty.crosses() {
			return Err("malformed region boundary".into());
		}
		match home {
			Home::Order => order = true,
			Home::Whole(slot) => {
				whole.push(slot);
				last = None;
			}
			Home::Element(slot, 0) => {
				whole.push(slot);
				last = Some((slot, 0));
			}
			Home::Element(slot, i) if last == Some((slot, i - 1)) => last = Some((slot, i)),
			_ => return Err("a qubit left its register".into()),
		}
	}
	if order != region.ordered {
		return Err("order token missing at a region boundary".into());
	}
	let mut expected = region.quantum.iter().map(|q| q.0).collect::<Vec<_>>();
	expected.sort_unstable();
	if exact && whole != expected {
		return Err("a region must return exactly the registers it was given".into());
	}
	Ok(())
}

impl<'a> Verifier<'a> {
	fn define(&mut self, a: &'a LArg, block: usize) -> Check {
		let slot = self.defs.get_mut(a.value).ok_or("linear value out of range")?;
		if slot.is_some() {
			return Err("linear value defined twice".into());
		}
		*slot = Some(Def { block, used: 0, ty: &a.ty, home: a.home });
		Ok(())
	}
	fn consume(&mut self, value: Lv, block: usize) -> Check {
		let d = self.defs.get_mut(value).and_then(Option::as_mut).ok_or("undefined linear value")?;
		if d.block != block {
			return Err("linear value used outside its block".into());
		}
		if d.used != 0 {
			return Err("linear value used twice".into());
		}
		d.used = 1;
		Ok(())
	}
	fn of(&self, value: Lv) -> (&'a LTy, Home) {
		let d = self.defs[value].as_ref().unwrap();
		(d.ty, d.home)
	}
	fn edge(&self, e: &super::ir::LEdge) -> Check {
		let target = self.program.blocks[e.target.index()].as_ref().ok_or("edge to nowhere")?;
		if e.linear.len() != target.linear.len() {
			return Err("edge passes the wrong number of linear values".into());
		}
		for (u, a) in e.linear.iter().zip(&target.linear) {
			if self.of(*u) != (&a.ty, a.home) {
				return Err("edge passes a qubit to the wrong place".into());
			}
		}
		Ok(())
	}
	fn bundle(&self, b: &[Lv]) -> Check<usize> {
		match b {
			[one] => match self.of(*one) {
				(LTy::Qubit, _) => Ok(1),
				(LTy::Reg { width, out }, _) if out.is_empty() => Ok(*width),
				_ => Err("operand is not a qubit or a whole register".into()),
			},
			many => {
				let Some((_, Home::Element(slot, 0))) = many.first().map(|v| self.of(*v)) else {
					return Err("bundle is not a register".into());
				};
				for (n, v) in many.iter().enumerate() {
					if self.of(*v) != (&LTy::Qubit, Home::Element(slot, n)) {
						return Err("bundle is not a register".into());
					}
				}
				Ok(many.len())
			}
		}
	}
	fn ordered(&self, i: &LInst, facts: &Facts<'_>) -> Check {
		let needed = match &i.op {
			LOp::Classical(c) => facts.can_fail(c),
			LOp::Take { proven, .. } => !proven,
			LOp::Measure { .. } | LOp::Reset { .. } => true,
			LOp::Call { region, .. } => self.program.regions[region.index()].ordered,
			_ => false,
		};
		if needed && i.order.is_none() {
			return Err("an instruction that can fail or sample has no order token".into());
		}
		Ok(())
	}
	fn instruction(&mut self, i: &'a LInst, region: &LRegion, block: usize) -> Check {
		let same = |v: &Self, operands: &mut dyn Iterator<Item = Lv>| -> Check {
			let mut results = i.results.iter();
			for o in operands {
				let r = results.next().ok_or("an operand is not returned")?;
				if v.of(o) != (&r.ty, r.home) {
					return Err("an operand comes back as something else".into());
				}
			}
			if results.next().is_some() {
				return Err("an operation invents a linear value".into());
			}
			Ok(())
		};
		match &i.op {
			LOp::Classical(_) => {
				if !i.results.is_empty() {
					return Err("classical work returns a qubit".into());
				}
			}
			LOp::Alloc { slot, width } => {
				let whole = matches!(&i.results[..], [r]
					if r.ty == LTy::whole(*width) && r.home == Home::Whole(*slot));
				let split = i.results.len() == *width
					&& i.results.iter().enumerate().all(|(n, r)| {
						r.ty == LTy::Qubit && r.home == Home::Element(*slot, n)
					});
				if !(whole || split) || !self.allocated.insert(*slot) {
					return Err("bad allocation".into());
				}
			}
			LOp::TakeStatic { reg, indices } => {
				let (LTy::Reg { width, out }, Home::Whole(slot)) = self.of(*reg) else {
					return Err("take from something that is not a register".into());
				};
				let mut gone = out.clone();
				for (n, index) in indices.iter().enumerate() {
					let r = i.results.get(n).ok_or("take returns too little")?;
					if index >= width
						|| !gone.insert(*index)
						|| r.ty != LTy::Qubit
						|| r.home != Home::Element(slot, *index)
					{
						return Err("element is out of range or already taken".into());
					}
				}
				let rest = LTy::Reg { width: *width, out: gone };
				if !matches!(&i.results[indices.len()..], [r]
					if r.ty == rest && r.home == Home::Whole(slot))
				{
					return Err("take loses the rest of the register".into());
				}
			}
			LOp::PutStatic { reg, elements } => {
				let (LTy::Reg { width, out }, Home::Whole(slot)) = self.of(*reg) else {
					return Err("put into something that is not a register".into());
				};
				let mut left = out.clone();
				for (index, q) in elements {
					if !left.remove(index)
						|| self.of(*q) != (&LTy::Qubit, Home::Element(slot, *index))
					{
						return Err("put into the wrong slot".into());
					}
				}
				let rest = LTy::Reg { width: *width, out: left };
				if !matches!(&i.results[..], [r] if r.ty == rest && r.home == Home::Whole(slot)) {
					return Err("put loses the register".into());
				}
			}
			LOp::Take { regs, operands, .. } => {
				let mut position = vec![0; regs.len()];
				for (n, (reg, index)) in operands.iter().enumerate() {
					let held = i.results.get(operands.len() + reg).ok_or("take loses a register")?;
					let r = &i.results[n];
					let width = match self.of(*regs.get(*reg).ok_or("take names no register")?) {
						(LTy::Reg { width, out }, _) if out.is_empty() => *width,
						_ => return Err("a checked take needs a whole register".into()),
					};
					if matches!(index, Index::Static(k) if *k >= width)
						|| r.ty != LTy::Qubit
						|| r.home != (Home::Taken { held: held.value, position: position[*reg] })
					{
						return Err("malformed checked take".into());
					}
					position[*reg] += 1;
				}
				if i.results.len() != operands.len() + regs.len() {
					return Err("take loses a register".into());
				}
				for (n, reg) in regs.iter().enumerate() {
					let (ty, home) = self.of(*reg);
					let LTy::Reg { width, .. } = ty else { return Err("not a register".into()) };
					let held = &i.results[operands.len() + n];
					if held.home != home || held.ty != (LTy::Held { width: *width, count: position[n] })
					{
						return Err("malformed held register".into());
					}
				}
			}
			LOp::Put { held, qubits } => {
				let (LTy::Held { width, count }, home) = self.of(*held) else {
					return Err("put without a matching take".into());
				};
				let fits = qubits.len() == *count
					&& qubits.iter().enumerate().all(|(position, q)| {
						self.of(*q) == (&LTy::Qubit, Home::Taken { held: *held, position })
					});
				if !fits
					|| !matches!(&i.results[..], [r] if r.ty == LTy::whole(*width) && r.home == home)
				{
					return Err("put does not match its take".into());
				}
			}
			LOp::Gate { operands, .. } => {
				let mut lanes = 1;
				for b in operands {
					let n = self.bundle(b)?;
					if n > 1 && lanes > 1 && n != lanes {
						return Err("broadcast widths differ".into());
					}
					lanes = lanes.max(n);
				}
				same(self, &mut operands.iter().flatten().copied())?;
			}
			LOp::Measure { operand, .. } | LOp::Reset { operand } => {
				if region.gate {
					return Err("sampling inside a gate".into());
				}
				self.bundle(operand)?;
				same(self, &mut operand.iter().copied())?;
			}
			LOp::Barrier { operands } | LOp::Payload { operands, .. } => {
				same(self, &mut operands.iter().copied())?;
			}
			LOp::Call { region, arguments, controls, .. } => {
				let callee = self.program.regions.get(region.index()).ok_or("no such region")?;
				let quantum = arguments
					.iter()
					.filter_map(|a| match a {
						LCallArg::Quantum(b) => Some(b),
						LCallArg::Classical(_) => None,
					})
					.collect::<Vec<_>>();
				if quantum.len() != callee.quantum.len() {
					return Err("call passes the wrong number of registers".into());
				}
				for (b, (_, width)) in quantum.iter().zip(&callee.quantum) {
					let n = self.bundle(b)?;
					if n != *width && !(callee.gate && *width == 1) {
						return Err("call passes a register of the wrong width".into());
					}
				}
				for b in controls {
					self.bundle(b)?;
				}
				same(self, &mut quantum.into_iter().chain(controls).flatten().copied())?;
			}
		}
		for r in &i.results {
			self.define(r, block)?;
		}
		if let Some((before, after)) = i.order {
			if self.of(before).0 != &LTy::Order {
				return Err("order token is not a token".into());
			}
			static ORDER: LTy = LTy::Order;
			if self.defs.get(after).is_none_or(Option::is_some) {
				return Err("order token defined twice".into());
			}
			self.defs[after] = Some(Def { block, used: 0, ty: &ORDER, home: Home::Order });
		}
		Ok(())
	}
}
