//! PROTOTYPE, throwaway. Promote today's quantum places into linear values.
use super::facts::Facts;
use super::ir::{
	Bundle, Home, Index, LArg, LBlock, LCallArg, LEdge, LInst, LOp, LProgram, LRegion, LTerm, LTy,
	Lv,
};
use crate::ssa::{
	self, BlockId, CallArgument, InstructionKind as K, Place, RegionId, SlotId, Terminator, Type,
	ValueId,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy)]
pub struct Options {
	/// Keep a register as separate qubits across blocks when nothing indexes it at run time.
	pub elements: bool,
	/// Skip the check on a take whose indices are shown in range and distinct.
	pub prove: bool,
	/// Keep a checked take open while the next use names the same indices.
	pub reuse: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Report {
	pub static_accesses: usize,
	pub whole_accesses: usize,
	pub dynamic_accesses: usize,
	pub takes: usize,
	pub proven_takes: usize,
	pub reused_takes: usize,
	pub ordered: usize,
	/// A take of the same run-time indices as an earlier one in another block of the
	/// region: the qubit would have had to stay out across an edge.
	pub held_across_blocks: usize,
	/// The same, inside one block, where a call or another use came between.
	pub retaken_in_block: usize,
}

enum State {
	Elements(Vec<Lv>),
	Open { reg: Lv, out: BTreeMap<usize, Lv> },
	Held { held: Lv, width: usize, taken: Vec<(Index, Lv)> },
}

/// How one operand names its qubits.
#[derive(Clone, Copy)]
enum Use {
	Whole,
	Element(Index),
}

struct Builder<'a, 'p> {
	facts: &'a Facts<'p>,
	options: Options,
	report: Report,
	next: Lv,
	elementwise: BTreeSet<SlotId>,
	types: BTreeMap<Lv, LTy>,
	homes: BTreeMap<Lv, Home>,
}

pub fn promote(program: &ssa::Program, options: Options) -> Result<(LProgram, Report), String> {
	let facts = Facts::new(program);
	promote_with(&facts, options)
}

pub fn promote_with(facts: &Facts<'_>, options: Options) -> Result<(LProgram, Report), String> {
	let program = facts.program;
	let width = |slot: SlotId| match program.slots[slot.index()].ty {
		Type::Qubit(n) => Some(n),
		_ => None,
	};
	let mut dynamic = BTreeSet::new();
	for block in program.blocks.iter().filter(|b| facts.reachable.contains(&b.id)) {
		for access in block.instructions.iter().flat_map(|i| &i.accesses) {
			if let (Some(w), Some(index)) =
				(width(access.place.slot), access.place.indices.first())
				&& facts.index(index, w).is_none()
			{
				dynamic.insert(access.place.slot);
			}
		}
	}
	let mut b = Builder {
		facts,
		options,
		report: Report::default(),
		next: 0,
		elementwise: program
			.slots
			.iter()
			.filter(|s| {
				options.elements && matches!(s.ty, Type::Qubit(_)) && !dynamic.contains(&s.id)
			})
			.map(|s| s.id)
			.collect(),
		types: BTreeMap::new(),
		homes: BTreeMap::new(),
	};
	let regions = program
		.regions
		.iter()
		.map(|r| LRegion {
			id: r.id,
			entry: r.entry,
			gate: r.gate,
			quantum: r.parameters.iter().filter_map(|s| Some((*s, width(*s)?))).collect(),
			ordered: facts.ordered[r.id.index()],
		})
		.collect::<Vec<_>>();
	let live = live(facts, &regions);
	let mut arguments = BTreeMap::new();
	for (id, slots) in &live {
		let mut list = vec![];
		for slot in slots {
			list.extend(b.values_for(*slot, width(*slot).unwrap()));
		}
		if regions[program.blocks[id.index()].region.index()].ordered {
			list.push(b.fresh(LTy::Order, Home::Order));
		}
		arguments.insert(*id, list);
	}
	let mut seen_takes = BTreeMap::<(RegionId, SlotId, Vec<ValueId>), BlockId>::new();
	let mut blocks = vec![];
	for block in &program.blocks {
		blocks.push(match arguments.get(&block.id) {
			Some(linear) => Some(b.block(block, linear, &live, &regions, &mut seen_takes)?),
			None => None,
		});
	}
	let next = b.next;
	Ok((LProgram { regions, blocks, entry: program.entry, next }, b.report))
}

/// Quantum slots allocated on entry to each reachable block.
fn live(facts: &Facts<'_>, regions: &[LRegion]) -> BTreeMap<BlockId, BTreeSet<SlotId>> {
	let program = facts.program;
	let mut live = BTreeMap::<BlockId, BTreeSet<SlotId>>::new();
	let mut work = vec![];
	for r in regions {
		live.insert(r.entry, r.quantum.iter().map(|q| q.0).collect());
		work.push(r.entry);
	}
	while let Some(id) = work.pop() {
		let block = &program.blocks[id.index()];
		let mut out = live[&id].clone();
		out.extend(block.instructions.iter().filter_map(|i| match i.kind {
			K::Allocate { slot, .. } => Some(slot),
			_ => None,
		}));
		for e in block.terminator.as_ref().unwrap().edges() {
			let next = match live.get(&e.target) {
				None => out.clone(),
				Some(old) => old.intersection(&out).copied().collect(),
			};
			if live.get(&e.target) != Some(&next) {
				live.insert(e.target, next);
				work.push(e.target);
			}
		}
	}
	live
}

impl Builder<'_, '_> {
	fn fresh(&mut self, ty: LTy, home: Home) -> LArg {
		let value = self.next;
		self.next += 1;
		self.types.insert(value, ty.clone());
		self.homes.insert(value, home);
		LArg { value, ty, home }
	}
	/// A new version of the same qubits.
	fn again(&mut self, value: Lv) -> LArg {
		self.fresh(self.types[&value].clone(), self.homes[&value])
	}
	fn values_for(&mut self, slot: SlotId, width: usize) -> Vec<LArg> {
		if self.elementwise.contains(&slot) {
			(0..width).map(|i| self.fresh(LTy::Qubit, Home::Element(slot, i))).collect()
		} else {
			vec![self.fresh(LTy::whole(width), Home::Whole(slot))]
		}
	}
	fn width(&self, slot: SlotId) -> Option<usize> {
		match self.facts.program.slots[slot.index()].ty {
			Type::Qubit(n) => Some(n),
			_ => None,
		}
	}
	fn classify(&mut self, place: &Place) -> (SlotId, Use) {
		let width = self.width(place.slot).unwrap();
		let how = match place.indices.first() {
			None if width == 1 => Use::Element(Index::Static(0)),
			None => Use::Whole,
			Some(v) => Use::Element(
				self.facts.index(v, width).map_or(Index::Dynamic(*v), Index::Static),
			),
		};
		match how {
			Use::Whole => self.report.whole_accesses += 1,
			Use::Element(Index::Static(_)) => self.report.static_accesses += 1,
			Use::Element(Index::Dynamic(_)) => self.report.dynamic_accesses += 1,
		}
		(place.slot, how)
	}
	#[allow(clippy::too_many_arguments)]
	fn block(
		&mut self,
		block: &ssa::Block,
		linear: &[LArg],
		live: &BTreeMap<BlockId, BTreeSet<SlotId>>,
		regions: &[LRegion],
		seen_takes: &mut BTreeMap<(RegionId, SlotId, Vec<ValueId>), BlockId>,
	) -> Result<LBlock, String> {
		let mut c = Cursor { states: BTreeMap::new(), order: None, out: vec![], block: block.id, region: block.region };
		let mut args = linear.iter();
		for slot in &live[&block.id] {
			let state = if self.elementwise.contains(slot) {
				let n = self.width(*slot).unwrap();
				State::Elements(args.by_ref().take(n).map(|a| a.value).collect())
			} else {
				State::Open { reg: args.next().unwrap().value, out: BTreeMap::new() }
			};
			c.states.insert(*slot, state);
		}
		c.order = args.next().map(|a| a.value);
		for (origin, item) in block.instructions.iter().enumerate() {
			self.instruction(item, origin, &mut c, regions, seen_takes);
		}
		let slots = c.states.keys().copied().collect::<Vec<_>>();
		let end = block.instructions.len();
		let mut finals = vec![];
		for slot in slots {
			self.close(slot, &mut c, end);
			match &c.states[&slot] {
				State::Elements(e) => finals.extend(e.iter().copied()),
				State::Open { reg, .. } => finals.push(*reg),
				State::Held { .. } => return Err("register still held".into()),
			}
		}
		finals.extend(c.order);
		let edge = |e: &ssa::Edge| LEdge {
			target: e.target,
			classical: e.arguments.clone(),
			linear: finals.clone(),
		};
		let term = match block.terminator.as_ref().unwrap() {
			Terminator::Jump(e) => LTerm::Jump(edge(e)),
			Terminator::Branch { condition, then_edge, else_edge } => LTerm::Branch {
				condition: *condition,
				then_edge: edge(then_edge),
				else_edge: edge(else_edge),
			},
			Terminator::Return { value, .. } => LTerm::Exit { value: *value, linear: finals },
			Terminator::End { .. } => LTerm::Exit { value: None, linear: finals },
		};
		Ok(LBlock {
			id: block.id,
			region: block.region,
			classical: block.arguments.iter().map(|a| a.id).collect(),
			linear: linear.to_vec(),
			instructions: c.out,
			term,
		})
	}
	fn emit(&mut self, c: &mut Cursor, op: LOp, results: Vec<LArg>, ordered: bool, origin: usize) {
		let order = ordered.then(|| {
			let before = c.order.expect("an ordered instruction in an unordered region");
			let after = self.fresh(LTy::Order, Home::Order).value;
			c.order = Some(after);
			self.report.ordered += 1;
			(before, after)
		});
		c.out.push(LInst { op, results, order, memory: None, span: None, origin });
	}
	/// Put everything back, leaving one whole register.
	fn close(&mut self, slot: SlotId, c: &mut Cursor, origin: usize) {
		match c.states.remove(&slot).unwrap() {
			State::Open { reg, out } if !out.is_empty() => {
				let LTy::Reg { width, .. } = self.types[&reg] else { panic!() };
				let whole = self.fresh(LTy::whole(width), Home::Whole(slot));
				let value = whole.value;
				self.emit(
					c,
					LOp::PutStatic { reg, elements: out.into_iter().collect() },
					vec![whole],
					false,
					origin,
				);
				c.states.insert(slot, State::Open { reg: value, out: BTreeMap::new() });
			}
			State::Held { held, width, taken } => {
				let whole = self.fresh(LTy::whole(width), Home::Whole(slot));
				let value = whole.value;
				let qubits = taken.into_iter().map(|t| t.1).collect();
				self.emit(c, LOp::Put { held, qubits }, vec![whole], false, origin);
				c.states.insert(slot, State::Open { reg: value, out: BTreeMap::new() });
			}
			state => {
				c.states.insert(slot, state);
			}
		}
	}
	/// Make every operand of one operation available, then return its bundles.
	fn acquire(
		&mut self,
		uses: &[(SlotId, Use)],
		c: &mut Cursor,
		seen_takes: &mut BTreeMap<(RegionId, SlotId, Vec<ValueId>), BlockId>,
		item: &ssa::Instruction,
		origin: usize,
	) -> Vec<Bundle> {
		let mut checked = vec![];
		for slot in uses.iter().map(|u| u.0).collect::<BTreeSet<_>>() {
			let named = uses
				.iter()
				.filter(|u| u.0 == slot)
				.filter_map(|u| match u.1 {
					Use::Element(i) => Some(i),
					Use::Whole => None,
				})
				.collect::<Vec<_>>();
			let whole = named.is_empty();
			if let State::Held { taken, .. } = &c.states[&slot] {
				let same = named.iter().all(|i| taken.iter().any(|t| t.0 == *i));
				if self.options.reuse && !whole && same {
					if named.iter().any(|i| matches!(i, Index::Dynamic(_))) {
						self.report.reused_takes += 1;
					}
					continue;
				}
				self.close(slot, c, origin);
			}
			if whole {
				self.close(slot, c, origin);
			} else if named.iter().any(|i| matches!(i, Index::Dynamic(_))) {
				self.close(slot, c, origin);
				checked.push(slot);
			} else if let State::Open { reg, out } = &c.states[&slot] {
				let (reg, mut out) = (*reg, out.clone());
				let missing = named
					.iter()
					.filter_map(|i| match i {
						Index::Static(i) if !out.contains_key(i) => Some(*i),
						_ => None,
					})
					.collect::<BTreeSet<_>>();
				if !missing.is_empty() {
					let LTy::Reg { width, out: mut gone } = self.types[&reg].clone() else {
						panic!()
					};
					let mut results = vec![];
					for i in &missing {
						let q = self.fresh(LTy::Qubit, Home::Element(slot, *i));
						out.insert(*i, q.value);
						gone.insert(*i);
						results.push(q);
					}
					let rest = self.fresh(LTy::Reg { width, out: gone }, Home::Whole(slot));
					let value = rest.value;
					results.push(rest);
					let indices = missing.into_iter().collect();
					self.emit(c, LOp::TakeStatic { reg, indices }, results, false, origin);
					c.states.insert(slot, State::Open { reg: value, out });
				}
			}
		}
		if !checked.is_empty() {
			self.take(uses, &checked, c, seen_takes, item, origin);
		}
		uses.iter()
			.map(|(slot, how)| match (&c.states[slot], how) {
				(State::Elements(e), Use::Whole) => e.clone(),
				(State::Elements(e), Use::Element(Index::Static(i))) => vec![e[*i]],
				(State::Open { reg, .. }, Use::Whole) => vec![*reg],
				(State::Open { out, .. }, Use::Element(Index::Static(i))) => vec![out[i]],
				(State::Held { taken, .. }, Use::Element(i)) => {
					vec![taken.iter().find(|t| t.0 == *i).unwrap().1]
				}
				_ => panic!("operand was not acquired"),
			})
			.collect()
	}
	fn take(
		&mut self,
		uses: &[(SlotId, Use)],
		checked: &[SlotId],
		c: &mut Cursor,
		seen_takes: &mut BTreeMap<(RegionId, SlotId, Vec<ValueId>), BlockId>,
		item: &ssa::Instruction,
		origin: usize,
	) {
		let regs = checked
			.iter()
			.map(|s| match &c.states[s] {
				State::Open { reg, .. } => *reg,
				_ => panic!("take from an open register"),
			})
			.collect::<Vec<_>>();
		let operands = uses
			.iter()
			.filter_map(|(slot, how)| match how {
				Use::Element(i) => checked.iter().position(|s| s == slot).map(|n| (n, *i)),
				Use::Whole => None,
			})
			.collect::<Vec<_>>();
		let mut proven = self.options.prove;
		for (n, slot) in checked.iter().enumerate() {
			let (mut run, mut fixed) = (vec![], vec![]);
			for (m, i) in &operands {
				match i {
					Index::Dynamic(v) if *m == n => run.push(*v),
					Index::Static(i) if *m == n => fixed.push(*i),
					_ => {}
				}
			}
			proven &= self.facts.proven(&run, &fixed, self.width(*slot).unwrap());
			if let Some(earlier) = seen_takes.insert((c.region, *slot, run), c.block) {
				if earlier == c.block {
					self.report.retaken_in_block += 1;
				} else {
					self.report.held_across_blocks += 1;
				}
			}
		}
		self.report.takes += 1;
		self.report.proven_takes += usize::from(proven);
		let first_held = self.next + operands.len();
		let mut positions = vec![0usize; checked.len()];
		let mut results = vec![];
		let mut taken = vec![vec![]; checked.len()];
		for (n, i) in &operands {
			let home = Home::Taken { held: first_held + n, position: positions[*n] };
			positions[*n] += 1;
			let q = self.fresh(LTy::Qubit, home);
			taken[*n].push((*i, q.value));
			results.push(q);
		}
		for ((slot, taken), count) in checked.iter().zip(taken).zip(positions) {
			let width = self.width(*slot).unwrap();
			let held = self.fresh(LTy::Held { width, count }, Home::Whole(*slot));
			c.states.insert(*slot, State::Held { held: held.value, width, taken });
			results.push(held);
		}
		self.emit(c, LOp::Take { regs, operands, proven }, results, !proven, origin);
		c.out.last_mut().unwrap().span = item.span;
	}
	/// Record new versions of every operand after an operation.
	fn release(&mut self, uses: &[(SlotId, Use)], bundles: &[Bundle], c: &mut Cursor) -> Vec<LArg> {
		let mut results = vec![];
		for ((slot, how), bundle) in uses.iter().zip(bundles) {
			let news = bundle.iter().map(|v| self.again(*v)).collect::<Vec<_>>();
			let mut values = news.iter().map(|n| n.value);
			match (c.states.get_mut(slot).unwrap(), how) {
				(State::Elements(e), Use::Whole) => *e = values.collect(),
				(State::Elements(e), Use::Element(Index::Static(i))) => e[*i] = values.next().unwrap(),
				(State::Open { reg, .. }, Use::Whole) => *reg = values.next().unwrap(),
				(State::Open { out, .. }, Use::Element(Index::Static(i))) => {
					out.insert(*i, values.next().unwrap());
				}
				(State::Held { taken, .. }, Use::Element(i)) => {
					taken.iter_mut().find(|t| t.0 == *i).unwrap().1 = values.next().unwrap();
				}
				_ => panic!("operand was not acquired"),
			}
			results.extend(news);
		}
		results
	}
	fn instruction(
		&mut self,
		item: &ssa::Instruction,
		origin: usize,
		c: &mut Cursor,
		regions: &[LRegion],
		seen_takes: &mut BTreeMap<(RegionId, SlotId, Vec<ValueId>), BlockId>,
	) {
		let memory = item.results.last().filter(|r| r.ty == Type::Memory).map(|r| r.id);
		let places: Vec<&Place> = match &item.kind {
			K::Allocate { slot, .. } => {
				let width = self.width(*slot).unwrap();
				let results = self.values_for(*slot, width);
				let state = if self.elementwise.contains(slot) {
					State::Elements(results.iter().map(|r| r.value).collect())
				} else {
					State::Open { reg: results[0].value, out: BTreeMap::new() }
				};
				c.states.insert(*slot, state);
				self.emit(c, LOp::Alloc { slot: *slot, width }, results, false, origin);
				c.out.last_mut().unwrap().memory = memory;
				return;
			}
			K::Gate { operands, .. } => operands.iter().collect(),
			K::Measure { place, .. } | K::Reset { place, .. } => vec![place],
			K::Barrier { places, .. } | K::Payload { places, .. } => places.iter().collect(),
			K::Call { arguments, controls, .. } => arguments
				.iter()
				.filter_map(|a| match a {
					CallArgument::Reference { place, .. } if self.width(place.slot).is_some() => {
						Some(place)
					}
					_ => None,
				})
				.chain(controls)
				.collect(),
			_ => {
				let ordered = self.facts.can_fail(item);
				self.emit(c, LOp::Classical(item.clone()), vec![], ordered, origin);
				c.out.last_mut().unwrap().span = item.span;
				return;
			}
		};
		let uses = places.iter().map(|p| self.classify(p)).collect::<Vec<_>>();
		let bundles = self.acquire(&uses, c, seen_takes, item, origin);
		let results = self.release(&uses, &bundles, c);
		let mut given = bundles.into_iter();
		let mut ordered = false;
		let op = match &item.kind {
			K::Gate { gate, arguments, modifiers, .. } => LOp::Gate {
				gate: *gate,
				arguments: arguments.clone(),
				modifiers: modifiers.clone(),
				operands: given.collect(),
			},
			K::Measure { .. } => {
				ordered = true;
				LOp::Measure { operand: given.next().unwrap(), result: item.results[0].id }
			}
			K::Reset { .. } => {
				ordered = true;
				LOp::Reset { operand: given.next().unwrap() }
			}
			K::Barrier { .. } => LOp::Barrier { operands: given.flatten().collect() },
			K::Payload { capture, .. } => {
				LOp::Payload { capture: *capture, operands: given.flatten().collect() }
			}
			K::Call { region, arguments, modifiers, .. } => {
				let arguments = arguments
					.iter()
					.map(|a| match a {
						CallArgument::Reference { place, .. } if self.width(place.slot).is_some() => {
							LCallArg::Quantum(given.next().unwrap())
						}
						a => LCallArg::Classical(a.clone()),
					})
					.collect::<Vec<_>>();
				ordered = regions[region.index()].ordered
					|| arguments.iter().any(|a| matches!(a, LCallArg::Classical(CallArgument::Reference { place, .. })
						if place.indices.iter().any(|i| !self.facts.constants.contains_key(i))));
				LOp::Call {
					region: *region,
					arguments,
					controls: given.collect(),
					modifiers: modifiers.clone(),
					result: item.results.first().filter(|r| r.ty != Type::Memory).map(|r| r.id),
				}
			}
			_ => unreachable!(),
		};
		self.emit(c, op, results, ordered, origin);
		let last = c.out.last_mut().unwrap();
		last.memory = memory;
		last.span = item.span;
		if !self.options.reuse {
			for slot in uses.iter().map(|u| u.0).collect::<BTreeSet<_>>() {
				if matches!(c.states[&slot], State::Held { .. }) {
					self.close(slot, c, origin);
				}
			}
		}
	}
}
struct Cursor {
	states: BTreeMap<SlotId, State>,
	order: Option<Lv>,
	out: Vec<LInst>,
	block: BlockId,
	region: RegionId,
}
