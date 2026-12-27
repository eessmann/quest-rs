//! A whole register, held remainder and static remainder all carry the same
//! physical interval. Only a take changes which subinterval a result names.
use super::super::{Address, RuntimeCause, repetition::BoundPower};
use crate::ssa::{Block, Instruction, InstructionKind as K, LinearId};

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

/// A checked group's first selection identifies its consumer.
pub(in crate::vm) struct Selection {
	first: usize,
	consumer: usize,
	resolved: Resolved,
}

/// The call consumes these in the same order as the source checks.
#[derive(Default)]
pub(in crate::vm) struct Resolved {
	pub power: Option<BoundPower>,
	pub references: Vec<Address>,
}

/// Direct indexing for the dense IDs produced by promotion. A sorted
/// list covers sparse edits without allocating by the largest ID.
pub(in crate::vm) struct Registers {
	base: usize,
	ids: Vec<usize>,
	values: Vec<Wires>,
	checked: Vec<Selection>,
}

impl Registers {
	pub fn new<R, M>(block: &Block<R, M>) -> Self {
		let definitions = || {
			block
				.linear_arguments
				.iter()
				.map(|v| v.id)
				.chain(
					block
						.instructions
						.iter()
						.flat_map(Instruction::linear_definitions),
				)
				.map(LinearId::index)
		};
		let base = definitions().min().unwrap_or_default();
		let len = definitions().count();
		let ids = if definitions().any(|id| id.saturating_sub(base) >= len) {
			let mut ids = Vec::with_capacity(len);
			ids.extend(definitions());
			ids.sort_unstable();
			ids
		} else {
			Vec::new()
		};
		// Pair a check with its consumer by the first selection. Independent
		// instructions can intervene and source spans need not be unique.
		let count = block
			.instructions
			.iter()
			.filter(|i| matches!(i.kind, K::CheckedTake { .. }))
			.count();
		let mut checked = Vec::with_capacity(count);
		if count > 0 {
			for item in &block.instructions {
				if matches!(item.kind, K::CheckedTake { .. })
					&& let Some(first) = item.linear_results.get(item.linear_operands.len())
				{
					checked.push(Selection {
						first: first.id.index(),
						consumer: 0,
						resolved: Resolved::default(),
					});
				}
			}
			checked.sort_unstable_by_key(|entry| entry.first);
			for (index, item) in block.instructions.iter().enumerate() {
				if let Some(id) = item.linear_operands.first()
					&& let Ok(i) = checked.binary_search_by_key(&id.index(), |entry| entry.first)
					&& let Some(entry) = checked.get_mut(i)
				{
					entry.consumer = index;
				}
			}
		}
		Self {
			base,
			ids,
			values: vec![Wires::default(); len],
			checked,
		}
	}

	pub fn consumer(&self, id: LinearId) -> Option<usize> {
		let i = self
			.checked
			.binary_search_by_key(&id.index(), |entry| entry.first)
			.ok()?;
		Some(self.checked.get(i)?.consumer)
	}

	pub fn selection(&mut self, id: LinearId) -> Option<&mut Resolved> {
		let index = self
			.checked
			.binary_search_by_key(&id.index(), |entry| entry.first)
			.ok()?;
		Some(&mut self.checked.get_mut(index)?.resolved)
	}

	fn position(&self, id: LinearId) -> Option<usize> {
		if self.ids.is_empty() {
			id.index().checked_sub(self.base)
		} else {
			self.ids.binary_search(&id.index()).ok()
		}
	}

	pub fn get<E>(&self, id: LinearId) -> Result<Wires, RuntimeCause<E>> {
		self.position(id)
			.and_then(|i| self.values.get(i))
			.copied()
			.filter(|w| w.width > 0)
			.ok_or(RuntimeCause::InvalidVerifiedProgram(
				"undefined linear operand",
			))
	}

	pub fn resolve<E>(&self, ids: &[LinearId]) -> Result<Vec<Wires>, RuntimeCause<E>> {
		let mut wires = Vec::with_capacity(ids.len());
		for &id in ids {
			wires.push(self.get(id)?);
		}
		Ok(wires)
	}

	pub fn set<E>(&mut self, id: LinearId, wires: Wires) -> Result<(), RuntimeCause<E>> {
		let slot = self
			.position(id)
			.and_then(|i| self.values.get_mut(i))
			.ok_or(RuntimeCause::InvalidVerifiedProgram(
				"undefined linear result",
			))?;
		*slot = wires;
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
