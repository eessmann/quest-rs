//! A whole register, held remainder and static remainder all carry the same
//! physical interval. Only a take changes which subinterval a result names.
use super::super::RuntimeCause;
use crate::ssa::linear::{Block, Instruction, InstructionKind as K, LinearId};

#[derive(Clone, Copy, Default)]
pub(super) struct Wires {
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

/// Direct indexing for the dense IDs produced by promotion. After edits,
/// use a sorted list of definitions rather than allocating by the largest ID.
pub(super) struct Registers {
	base: usize,
	ids: Vec<usize>,
	values: Vec<Wires>,
	checked: Vec<(usize, usize)>,
}

impl Registers {
	pub fn new(block: &Block) -> Self {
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
					checked.push((first.id.index(), 0));
				}
			}
			checked.sort_unstable();
			for (index, item) in block.instructions.iter().enumerate() {
				if let Some(id) = item.linear_operands.first()
					&& let Ok(i) = checked.binary_search_by_key(&id.index(), |&(key, _)| key)
					&& let Some(entry) = checked.get_mut(i)
				{
					entry.1 = index;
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
			.binary_search_by_key(&id.index(), |&(key, _)| key)
			.ok()?;
		Some(self.checked.get(i)?.1)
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
	pub fn forward<E>(&mut self, item: &Instruction) -> Result<(), RuntimeCause<E>> {
		for (&source, result) in item.linear_operands.iter().zip(&item.linear_results) {
			self.set(result.id, self.get(source)?)?;
		}
		Ok(())
	}
}
