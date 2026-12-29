//! A whole register, held remainder and static remainder all carry the same
//! physical interval. Only a take changes which subinterval a result names.
use super::super::{RuntimeCause, repetition::BoundPower};
use crate::ssa::{Block, Instruction, InstructionKind as K, LinearId, LinearType};

#[derive(Clone, Copy, Default)]
pub(in crate::vm) struct Wires {
	pub base: usize,
	pub width: usize,
}

impl Wires {
	pub const fn lane(self, index: usize) -> Self {
		Self {
			base: if self.width == 1 {
				self.base
			} else {
				self.base.saturating_add(index)
			},
			width: 1,
		}
	}

	pub const fn range(self) -> std::ops::Range<usize> {
		self.base..self.base.saturating_add(self.width)
	}
}

/// The arena has a window per active block. Dense IDs index (base,
/// width) pairs. Sparse IDs need a sorted key, but a single wire never
/// needs a stored width. Only register intervals need a third word.
/// The tail holds checked groups keyed by the first selected ID.
#[derive(Clone, Copy, Default)]
pub(in crate::vm) struct Window {
	start: usize,
	dense: Option<usize>,
	wide: usize,
	groups: usize,
}

#[derive(Default)]
pub(in crate::vm) struct Registers {
	words: Vec<usize>,
	current: Window,
}

fn wire_definitions<R, M>(
	block: &Block<R, M>,
) -> impl Iterator<Item = &crate::ssa::LinearValue> + Clone {
	block.linear_arguments.iter().chain(
		block
			.instructions
			.iter()
			.flat_map(|item| &item.linear_results),
	)
}

const fn single(ty: &LinearType) -> bool {
	matches!(ty, LinearType::Qubit | LinearType::Order)
}

fn dense<R, M>(block: &Block<R, M>) -> Option<(usize, usize)> {
	let mut first = usize::MAX;
	let mut last = 0;
	let mut count = 0usize;
	for id in block.linear_arguments.iter().map(|v| v.id).chain(
		block
			.instructions
			.iter()
			.flat_map(Instruction::linear_definitions),
	) {
		first = first.min(id.index());
		last = last.max(id.index());
		count = count.saturating_add(1);
	}
	(last.saturating_sub(first) < count).then_some((first, count))
}

/// Power and direction are stored alongside the selection, even if
/// other groups are checked before its consumer runs.
type Group = [usize; 4];

#[derive(Clone, Copy)]
pub(in crate::vm) struct Checked {
	pub power: Option<BoundPower>,
}

impl Registers {
	pub fn words<R, M>(block: &Block<R, M>) -> Option<usize> {
		let values = if let Some((_, len)) = dense(block) {
			len.checked_mul(2)?
		} else {
			wire_definitions(block).try_fold(0usize, |n, v| {
				n.checked_add(if single(&v.ty) { 2 } else { 3 })
			})?
		};
		let checked = block
			.instructions
			.iter()
			.filter(|i| matches!(i.kind, K::CheckedTake { .. }))
			.count();
		values.checked_add(checked.checked_mul(4)?)
	}

	pub fn new<R, M>(block: &Block<R, M>) -> Self {
		let mut stack = Self {
			words: Vec::with_capacity(Self::words(block).unwrap_or_default()),
			current: Window::default(),
		};
		stack.push(block);
		stack
	}

	pub fn reserve<E>(count: usize) -> Result<Self, RuntimeCause<E>> {
		Ok(Self {
			words: super::storage::reserve(count)?,
			current: Window::default(),
		})
	}

	pub fn push<R, M>(&mut self, block: &Block<R, M>) -> Window {
		let previous = self.current;
		let start = self.words.len();
		let (dense, wide) = if let Some((first, count)) = dense(block) {
			self.words
				.resize(start.saturating_add(count.saturating_mul(2)), 0);
			(Some(first), self.words.len())
		} else {
			// No valid wire has usize::MAX as its base.
			for v in wire_definitions(block).filter(|v| single(&v.ty)) {
				self.words.extend([v.id.index(), usize::MAX]);
			}
			let wide = self.words.len();
			if let Some(data) = self.words.get_mut(start..) {
				data.as_chunks_mut::<2>()
					.0
					.sort_unstable_by_key(|&[key, _]| key);
			}
			for v in wire_definitions(block).filter(|v| !single(&v.ty)) {
				self.words.extend([v.id.index(), 0, 0]);
			}
			if let Some(data) = self.words.get_mut(wide..) {
				data.as_chunks_mut::<3>()
					.0
					.sort_unstable_by_key(|&[key, ..]| key);
			}
			(None, wide)
		};
		let groups = self.words.len();
		self.current = Window {
			start,
			dense,
			wide,
			groups,
		};
		for item in &block.instructions {
			if matches!(item.kind, K::CheckedTake { .. })
				&& let Some(first) = item.linear_results.get(item.linear_operands.len())
			{
				self.words.extend([first.id.index(), 0, 0, 0]);
			}
		}
		if let Some(data) = self.words.get_mut(groups..)
			&& !data.is_empty()
		{
			let entries = data.as_chunks_mut::<4>().0;
			entries.sort_unstable_by_key(|&[key, ..]| key);
			for (index, item) in block.instructions.iter().enumerate() {
				if let Some(id) = item.linear_operands.first()
					&& let Ok(i) = entries.binary_search_by_key(&id.index(), |&[key, ..]| key)
					&& let Some([_, consumer, ..]) = entries.get_mut(i)
				{
					*consumer = index;
				}
			}
		}
		previous
	}

	// A failed backend can interrupt a nested visit before any pop.
	pub fn clear(&mut self) {
		self.words.clear();
		self.current = Window::default();
	}

	pub fn pop(&mut self, previous: Window) {
		self.words.truncate(self.current.start);
		self.current = previous;
	}

	fn group(&self, id: LinearId) -> Option<usize> {
		let entries = self.words.get(self.current.groups..)?.as_chunks::<4>().0;
		entries
			.binary_search_by_key(&id.index(), |&[key, ..]| key)
			.ok()
	}

	fn selection_record(&self, id: LinearId) -> Option<&Group> {
		if self.current.groups == self.words.len() {
			return None;
		}
		self.words
			.get(self.current.groups..)?
			.as_chunks::<4>()
			.0
			.get(self.group(id)?)
	}

	pub fn consumer(&self, id: LinearId) -> Option<usize> {
		let &[_, index, ..] = self.selection_record(id)?;
		Some(index)
	}
	pub fn selection(&self, id: LinearId) -> Option<Checked> {
		let &[_, _, direction, count] = self.selection_record(id)?;
		Some(Checked {
			power: BoundPower::from_record(direction, count),
		})
	}

	pub fn hold<E>(
		&mut self,
		id: LinearId,
		power: Option<BoundPower>,
	) -> Result<(), RuntimeCause<E>> {
		let invalid = || RuntimeCause::InvalidVerifiedProgram("checked operation");
		let i = self.group(id).ok_or_else(invalid)?;
		let [_, _, direction, count] = self
			.words
			.get_mut(self.current.groups..)
			.and_then(|v| v.as_chunks_mut::<4>().0.get_mut(i))
			.ok_or_else(invalid)?;
		(*direction, *count) = power.map_or((0, 0), BoundPower::record);
		Ok(())
	}

	fn position(&self, id: LinearId) -> Option<std::ops::Range<usize>> {
		let Window {
			start,
			dense,
			wide,
			groups,
		} = self.current;
		if let Some(first) = dense {
			let index = id
				.index()
				.checked_sub(first)?
				.checked_mul(2)?
				.checked_add(start)?;
			return (index < groups).then(|| index..index.saturating_add(2));
		}
		let pairs = self.words.get(start..wide)?.as_chunks::<2>().0;
		if let Ok(i) = pairs.binary_search_by_key(&id.index(), |&[key, _]| key) {
			let index = start.checked_add(i.checked_mul(2)?)?.checked_add(1)?;
			return Some(index..index.checked_add(1)?);
		}
		let triples = self.words.get(wide..groups)?.as_chunks::<3>().0;
		let i = triples
			.binary_search_by_key(&id.index(), |&[key, ..]| key)
			.ok()?;
		let index = wide.checked_add(i.checked_mul(3)?)?.checked_add(1)?;
		Some(index..index.checked_add(2)?)
	}

	pub fn get<E>(&self, id: LinearId) -> Result<Wires, RuntimeCause<E>> {
		match self.position(id).and_then(|i| self.words.get(i)) {
			Some(&[base]) if base != usize::MAX => Ok(Wires { base, width: 1 }),
			Some(&[base, width]) if width != 0 => Ok(Wires { base, width }),
			_ => Err(RuntimeCause::InvalidVerifiedProgram(
				"undefined linear operand",
			)),
		}
	}
	pub fn resolve<E>(&self, ids: &[LinearId]) -> Result<Vec<Wires>, RuntimeCause<E>> {
		let mut wires = Vec::with_capacity(ids.len());
		for &id in ids {
			wires.push(self.get(id)?);
		}
		Ok(wires)
	}

	pub fn set<E>(&mut self, id: LinearId, wires: Wires) -> Result<(), RuntimeCause<E>> {
		match self.position(id).and_then(|i| self.words.get_mut(i)) {
			Some([base]) if wires.width == 1 => *base = wires.base,
			Some([base, width]) => (*base, *width) = (wires.base, wires.width),
			_ => {
				return Err(RuntimeCause::InvalidVerifiedProgram(
					"undefined linear result",
				));
			}
		}
		Ok(())
	}

	// Operations and puts preserve positions. For both puts only the
	// remainder prefix has results. The restored selections need no lookup.
	pub fn forward<E>(
		&mut self,
		item: &Instruction<impl Sized, impl Sized>,
	) -> Result<(), RuntimeCause<E>> {
		for (&source, result) in item.linear_operands.iter().zip(&item.linear_results) {
			self.set(result.id, self.get(source)?)?;
		}
		Ok(())
	}
}
