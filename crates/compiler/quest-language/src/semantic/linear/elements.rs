//! Keep the current version of every selected element until its register is needed whole.
use super::{
	Builder, K, LinearId, LinearType, SemanticError, SlotId, SourceSpan, operation, whole,
};
use std::collections::BTreeMap;

pub(super) struct Take {
	position: usize,
	elements: BTreeMap<usize, LinearId>,
}

impl<R: super::Destination> Builder<'_, R> {
	pub(super) fn element(
		&mut self,
		slot: SlotId,
		index: usize,
		span: Option<SourceSpan>,
	) -> Result<&mut LinearId, SemanticError> {
		let width = self.width(slot)?;
		if !self.open.contains_key(&slot) {
			// Every open take also requires a matching put.
			self.values.instructions(2, 0)?;
			let mut op = operation(
				K::Take {
					indices: Vec::new(),
				},
				span,
			);
			let current = self
				.current
				.get_mut(&slot)
				.ok_or_else(|| SemanticError::invalid("missing register"))?;
			op.linear_operands.push(*current);
			let remainder = self.values.define(whole(width))?;
			*current = remainder.id;
			op.linear_results.push(remainder);
			self.open.insert(
				slot,
				Take {
					position: self.instructions.len(),
					elements: BTreeMap::new(),
				},
			);
			self.instructions.push(op);
		}
		let take = self
			.open
			.get_mut(&slot)
			.ok_or_else(|| SemanticError::invalid("missing open register"))?;
		// Extend the same take when a new element first occurs. Its qubit is
		// independent of all operations on elements already out.
		match take.elements.entry(index) {
			std::collections::btree_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
			std::collections::btree_map::Entry::Vacant(entry) => {
				let op = self
					.instructions
					.get_mut(take.position)
					.ok_or_else(|| SemanticError::invalid("missing take"))?;
				let (K::Take { indices }, Some(LinearType::Register { out, .. })) = (
					&mut op.kind,
					op.linear_results.first_mut().map(|r| &mut r.ty),
				) else {
					return Err(SemanticError::invalid("expected a register remainder"));
				};
				indices.push(index);
				out.push(index);
				let result = self.values.define(LinearType::Qubit)?;
				let id = result.id;
				op.linear_results.push(result);
				Ok(entry.insert(id))
			}
		}
	}

	pub(super) fn restore_all(&mut self) -> Result<(), SemanticError> {
		while let Some(slot) = self.open.keys().next().copied() {
			self.restore(slot)?;
		}
		Ok(())
	}

	pub(super) fn restore(&mut self, slot: SlotId) -> Result<(), SemanticError> {
		let Some(take) = self.open.remove(&slot) else {
			return Ok(());
		};
		let width = self.width(slot)?;
		let start = self
			.instructions
			.get(take.position)
			.ok_or_else(|| SemanticError::invalid("missing take"))?;
		let K::Take { indices } = &start.kind else {
			return Err(SemanticError::invalid("expected a take"));
		};
		let mut op = operation(K::Put, start.span);
		let current = self
			.current
			.get_mut(&slot)
			.ok_or_else(|| SemanticError::invalid("missing remainder"))?;
		op.linear_operands.push(*current);
		for index in indices {
			op.linear_operands.push(
				*take
					.elements
					.get(index)
					.ok_or_else(|| SemanticError::invalid("missing qubit at put"))?,
			);
		}
		let register = self.values.define(whole(width))?;
		*current = register.id;
		op.linear_results.push(register);
		self.instructions.push(op);
		Ok(())
	}
}
