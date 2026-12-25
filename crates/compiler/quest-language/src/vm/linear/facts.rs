//! PROTOTYPE, throwaway. Classical facts promotion needs: constants, which
//! instructions can fail, and simple index ranges.
use crate::classical::{ScalarType, ScalarValue};
use crate::ssa::{
	self, BlockId, CallArgument, InstructionKind as K, Place, Terminator, Type, ValueId,
};
use crate::syntax::{BinaryOperator as B, UnaryOperator as U};
use std::collections::{BTreeMap, BTreeSet};

pub struct Facts<'a> {
	pub program: &'a ssa::Program,
	pub constants: BTreeMap<ValueId, ScalarValue>,
	pub types: BTreeMap<ValueId, Type>,
	pub reachable: BTreeSet<BlockId>,
	pub ordered: Vec<bool>,
	definitions: BTreeMap<ValueId, (BlockId, usize)>,
	incoming: BTreeMap<ValueId, Vec<ValueId>>,
}
impl<'a> Facts<'a> {
	pub fn new(program: &'a ssa::Program) -> Self {
		let mut facts = Self {
			program,
			constants: BTreeMap::new(),
			types: BTreeMap::new(),
			reachable: BTreeSet::new(),
			ordered: vec![false; program.regions.len()],
			definitions: BTreeMap::new(),
			incoming: BTreeMap::new(),
		};
		for region in &program.regions {
			let mut stack = vec![region.entry];
			while let Some(id) = stack.pop() {
				if facts.reachable.insert(id) {
					let term = program.blocks[id.index()].terminator.as_ref().unwrap();
					stack.extend(term.edges().iter().map(|e| e.target));
				}
			}
		}
		for block in &program.blocks {
			for a in &block.arguments {
				facts.types.insert(a.id, a.ty.clone());
			}
			for (n, i) in block.instructions.iter().enumerate() {
				for r in &i.results {
					facts.types.insert(r.id, r.ty.clone());
					facts.definitions.insert(r.id, (block.id, n));
				}
			}
			if facts.reachable.contains(&block.id) {
				for e in block.terminator.iter().flat_map(Terminator::edges) {
					for (v, a) in
						e.arguments.iter().zip(&program.blocks[e.target.index()].arguments)
					{
						facts.incoming.entry(a.id).or_default().push(*v);
					}
				}
			}
		}
		// Same folding as today's verifier; repeat because ids need not be topological.
		loop {
			let before = facts.constants.len();
			for i in program.blocks.iter().flat_map(|b| &b.instructions) {
				let c = &facts.constants;
				let value = match &i.kind {
					K::Constant(v) => Some(*v),
					K::Unary { operator, value } => {
						c.get(value).and_then(|v| v.unary(*operator).ok())
					}
					K::Binary { operator, left, right } => c
						.get(left)
						.zip(c.get(right))
						.and_then(|(l, r)| l.binary(*operator, r).ok()),
					K::Cast { value, ty } => c.get(value).and_then(|v| v.cast(*ty).ok()),
					_ => None,
				};
				if let (Some(value), Some(result)) = (value, i.results.first()) {
					facts.constants.insert(result.id, value);
				}
			}
			if facts.constants.len() == before {
				break;
			}
		}
		// Calls are acyclic, so this settles within the call depth.
		loop {
			let mut changed = false;
			for block in program.blocks.iter().filter(|b| facts.reachable.contains(&b.id)) {
				let region = block.region.index();
				if !facts.ordered[region]
					&& block.instructions.iter().any(|i| facts.is_ordered(i))
				{
					facts.ordered[region] = true;
					changed = true;
				}
			}
			if !changed {
				break;
			}
		}
		facts
	}
	fn place_can_fail(&self, place: &Place) -> bool {
		let mut ty = self.program.slots[place.slot.index()].ty.clone();
		for index in &place.indices {
			let length = super::super::type_length(&ty).unwrap_or(0);
			if self.index(index, length).is_none() {
				return true;
			}
			ty = ty.indexed().unwrap_or(Type::Void);
		}
		false
	}
	pub fn index(&self, value: &ValueId, width: usize) -> Option<usize> {
		self.constants.get(value).and_then(|v| v.to_index(width).ok())
	}
	/// A classical failure, measurement or reset: what the order token sequences.
	pub fn is_ordered(&self, i: &ssa::Instruction) -> bool {
		match &i.kind {
			K::Measure { .. } | K::Reset { .. } => true,
			K::Gate { operands: p, .. } | K::Barrier { places: p, .. } | K::Payload { places: p, .. } => {
				p.iter().any(|p| self.place_can_fail(p))
			}
			K::Call { region, arguments, controls, .. } => {
				self.ordered[region.index()]
					|| controls.iter().any(|p| self.place_can_fail(p))
					|| arguments.iter().any(|a| match a {
						CallArgument::Reference { place, .. } => self.place_can_fail(place),
						CallArgument::Value(_) => false,
					})
			}
			_ => self.can_fail(i),
		}
	}
	/// Conservative: false only where the value rules show it cannot fail.
	pub fn can_fail(&self, i: &ssa::Instruction) -> bool {
		if i.results.first().is_some_and(|r| self.constants.contains_key(&r.id)) {
			return false;
		}
		let scalar = |v: &ValueId| match self.types.get(v) {
			Some(Type::Scalar(t)) => Some(*t),
			_ => None,
		};
		match &i.kind {
			K::Constant(_)
			| K::GateParameter { .. }
			| K::Capture { .. }
			| K::Allocate { .. }
			| K::AllocateArray { .. }
			| K::Array { .. }
			| K::Gate { .. }
			| K::Barrier { .. }
			| K::Payload { .. } => false,
			K::Unary { operator, value } => match operator {
				U::Not | U::Positive | U::Complement => false,
				U::Negate => matches!(scalar(value), Some(ScalarType::Int(_)) | None),
			},
			K::Binary { operator, left, right } => {
				let (l, r) = (scalar(left), scalar(right));
				let same = l.is_some() && l == r;
				match operator {
					B::And | B::Or => false,
					B::Equal
					| B::NotEqual
					| B::Less
					| B::LessEqual
					| B::Greater
					| B::GreaterEqual
					| B::BitAnd
					| B::BitOr
					| B::BitXor => !same,
					B::Add | B::Subtract | B::Multiply => {
						!(same && matches!(l, Some(ScalarType::Uint(_))))
							&& self.range(&i.results[0].id).is_none()
					}
					_ => true,
				}
			}
			K::Cast { value, ty } => {
				scalar(value) != Some(*ty) && self.range(&i.results[0].id).is_none()
			}
			K::RangeAdvance { step, .. } => {
				self.constants.get(step).is_none_or(|s| s.to_i128().is_ok_and(|s| s == 0))
			}
			K::Load { place, .. } | K::Store { place, .. } => self.place_can_fail(place),
			K::Index { value, index } => {
				let length =
					self.types.get(value).and_then(|t| super::super::type_length(t)).unwrap_or(0);
				self.index(index, length).is_none()
			}
			K::Input { .. } | K::Assert { .. } | K::Builtin { .. } => true,
			K::Call { .. } | K::Measure { .. } | K::Reset { .. } => true,
		}
	}
	/// An inclusive integer range, from constants and counted loops only.
	pub fn range(&self, value: &ValueId) -> Option<(i128, i128)> {
		self.range_in(value, &mut Vec::new())
	}
	fn range_in(&self, value: &ValueId, seen: &mut Vec<ValueId>) -> Option<(i128, i128)> {
		let limits = match self.types.get(value) {
			Some(Type::Scalar(ScalarType::Int(w))) => {
				let half = 1i128 << (w.value() - 1);
				(-half, half - 1)
			}
			Some(Type::Scalar(ScalarType::Uint(w))) => (0, (1i128 << w.value()) - 1),
			_ => return None,
		};
		let fits = |(l, h): (i128, i128)| (l >= limits.0 && h <= limits.1).then_some((l, h));
		if let Some(c) = self.constants.get(value) {
			let c = c.to_i128().ok()?;
			return Some((c, c));
		}
		if seen.contains(value) || seen.len() > 32 {
			return None;
		}
		seen.push(*value);
		let result = if let Some((block, n)) = self.definitions.get(value) {
			match &self.program.blocks[block.index()].instructions[*n].kind {
				K::Binary { operator, left, right } => {
					let (a, b) = self.range_in(left, seen).zip(self.range_in(right, seen))?;
					match operator {
						B::Add => fits((a.0 + b.0, a.1 + b.1)),
						B::Subtract => fits((a.0 - b.1, a.1 - b.0)),
						B::Multiply => {
							let p = [a.0 * b.0, a.0 * b.1, a.1 * b.0, a.1 * b.1];
							fits((*p.iter().min()?, *p.iter().max()?))
						}
						_ => None,
					}
				}
				K::Cast { value, .. } => self.range_in(value, seen).and_then(fits),
				_ => None,
			}
		} else {
			self.argument_range(value, seen)
		};
		seen.pop();
		result
	}
	/// The hull of a block argument's incoming values. A counted loop's own successor
	/// stays between the start values and the loop's end.
	fn argument_range(&self, value: &ValueId, seen: &mut Vec<ValueId>) -> Option<(i128, i128)> {
		let mut hull: Option<(i128, i128)> = None;
		let mut ends = vec![];
		let mut work = self.incoming.get(value)?.iter().map(|v| (*v, *value)).collect::<Vec<_>>();
		let mut visited = BTreeSet::from([*value]);
		while let Some((v, header)) = work.pop() {
			if !visited.insert(v) {
				continue;
			}
			if let Some((block, n)) = self.definitions.get(&v)
				&& let K::RangeAdvance { current, step, end } =
					&self.program.blocks[block.index()].instructions[*n].kind
				&& self.same_loop(current, &header)
			{
				let step = self.constants.get(step)?.to_i128().ok()?;
				let end = self.range_in(end, seen)?;
				ends.push((step, end));
				continue;
			}
			if !self.definitions.contains_key(&v) && !self.constants.contains_key(&v) {
				work.extend(self.incoming.get(&v)?.iter().map(|x| (*x, v)));
				continue;
			}
			let (l, h) = self.range_in(&v, seen)?;
			hull = Some(hull.map_or((l, h), |(a, b)| (a.min(l), b.max(h))));
		}
		let (mut low, mut high) = hull?;
		for (step, end) in ends {
			if step > 0 {
				high = high.max(end.1);
			} else {
				low = low.min(end.0);
			}
		}
		Some((low, high))
	}
	/// `current` is only ever a copy of `header`, passed along block arguments.
	fn same_loop(&self, current: &ValueId, header: &ValueId) -> bool {
		let mut work = vec![*current];
		let mut seen = BTreeSet::new();
		while let Some(v) = work.pop() {
			if v == *header || !seen.insert(v) {
				continue;
			}
			match self.incoming.get(&v) {
				Some(from) if !self.definitions.contains_key(&v) => work.extend(from),
				_ => return false,
			}
		}
		true
	}
	/// `base + offset`, following additions of constants.
	pub fn affine(&self, value: &ValueId) -> (Option<ValueId>, i128) {
		if let Some(c) = self.constants.get(value).and_then(|c| c.to_i128().ok()) {
			return (None, c);
		}
		if let Some((block, n)) = self.definitions.get(value) {
			match &self.program.blocks[block.index()].instructions[*n].kind {
				K::Binary { operator: operator @ (B::Add | B::Subtract), left, right } => {
					let (l, r) = (self.affine(left), self.affine(right));
					if r.0.is_none() {
						return (l.0, if *operator == B::Add { l.1 + r.1 } else { l.1 - r.1 });
					}
					if l.0.is_none() && *operator == B::Add {
						return (r.0, l.1 + r.1);
					}
				}
				K::Cast { value: inner, .. }
					if self.range(value).is_some() && self.range(inner).is_some() =>
				{
					return self.affine(inner);
				}
				_ => {}
			}
		}
		(Some(self.copy_of(*value)), 0)
	}
	/// `a` counts up from a start that is already above `b`.
	fn starts_after(&self, a: &(Option<ValueId>, i128), b: &(Option<ValueId>, i128)) -> bool {
		let Some(value) = a.0 else { return false };
		let Some(incoming) = self.incoming.get(&value) else { return false };
		let mut work = incoming.iter().map(|v| (*v, value)).collect::<Vec<_>>();
		let mut visited = BTreeSet::from([value]);
		while let Some((v, header)) = work.pop() {
			if !visited.insert(v) {
				continue;
			}
			if let Some((block, n)) = self.definitions.get(&v)
				&& let K::RangeAdvance { current, step, .. } =
					&self.program.blocks[block.index()].instructions[*n].kind
				&& self.same_loop(current, &header)
				&& self.constants.get(step).is_some_and(|s| s.to_i128().is_ok_and(|s| s > 0))
			{
				continue;
			}
			if !self.definitions.contains_key(&v) && !self.constants.contains_key(&v) {
				match self.incoming.get(&v) {
					Some(from) => work.extend(from.iter().map(|x| (*x, v))),
					None => return false,
				}
				continue;
			}
			let start = self.affine(&v);
			if start.0.map(|s| self.copy_of(s)) != b.0.map(|s| self.copy_of(s)) || start.1 + a.1 <= b.1 {
				return false;
			}
		}
		true
	}
	/// Follow a block argument that is only ever one other value.
	fn copy_of(&self, mut value: ValueId) -> ValueId {
		for _ in 0..64 {
			match self.incoming.get(&value).map(Vec::as_slice) {
				Some([first, rest @ ..]) if !self.definitions.contains_key(&value)
					&& rest.iter().all(|v| v == first) && *first != value => value = *first,
				_ => break,
			}
		}
		value
	}
	/// Both in `0..width`, and different from each other, whenever this runs.
	pub fn proven(&self, indices: &[ValueId], fixed: &[usize], width: usize) -> bool {
		let w = i128::try_from(width).unwrap();
		if !indices.iter().all(|v| self.range(v).is_some_and(|(l, h)| l >= 0 && h < w)) {
			return false;
		}
		let forms = indices.iter().map(|v| self.affine(v)).collect::<Vec<_>>();
		for (n, a) in forms.iter().enumerate() {
			for b in &forms[n + 1..] {
				let apart = a.0 == b.0 && a.1 != b.1;
				if !apart && !self.starts_after(a, b) && !self.starts_after(b, a) {
					return false;
				}
			}
			let (l, h) = self.range(&indices[n]).unwrap();
			if fixed.iter().any(|f| (l..=h).contains(&i128::try_from(*f).unwrap())) {
				return false;
			}
		}
		true
	}
}
