//! One bounds sequence and one distinctness check per operation.
use super::{Builder, Instruction, K, LinearType, Place, SemanticError, SlotId, operation, whole};
use crate::ssa::{GateModifier, linear::Check};
use std::collections::{BTreeMap, BTreeSet};

impl Builder<'_> {
	/// A nested index after the first always indexes a single qubit.
	/// Leave negatives, failed bounds and aliases to the checked path.
	pub(super) fn known(&self, places: &[Place]) -> Option<Vec<(SlotId, Option<usize>)>> {
		let mut seen = BTreeMap::<SlotId, BTreeSet<Option<usize>>>::new();
		places
			.iter()
			.map(|place| {
				let width = self.width(place.slot).ok()?;
				let element = if let Some((first, rest)) = place.indices.split_first() {
					let index = *self.indices.get(first)?;
					if index >= width || rest.iter().any(|id| self.indices.get(id) != Some(&0)) {
						return None;
					}
					(width > 1).then_some(index)
				} else {
					None
				};
				let previous = seen.entry(place.slot).or_default();
				if (element.is_none() && !previous.is_empty())
					|| previous.contains(&None)
					|| !previous.insert(element)
				{
					return None;
				}
				Some((place.slot, element))
			})
			.collect()
	}

	pub(super) fn checked(
		&mut self,
		mut op: Instruction,
		places: Vec<Place>,
	) -> Result<(), SemanticError> {
		self.values.instructions(2, 0)?;
		let mut positions = BTreeMap::new();
		let mut inputs = Vec::<(SlotId, usize)>::new();
		let mut selections = places.into_iter().map(|place| -> Result<_, SemanticError> {
			let register = *positions.entry(place.slot).or_insert_with(|| {
				let register = inputs.len();
				inputs.push((place.slot, 0));
				register
			});
			let (_, count) = inputs
				.get_mut(register)
				.ok_or_else(|| SemanticError::invalid("missing checked input"))?;
			*count = count
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("selection count overflow"))?;
			Ok(Check::Selection {
				register,
				indices: place.indices,
			})
		});
		let mut checks = Vec::new();
		match &op.kind {
			K::Gate { modifiers, .. } => checks.extend(powers(modifiers)),
			K::Call {
				arguments,
				modifiers,
				..
			} => {
				for argument in arguments {
					match argument {
						crate::ssa::linear::CallArgument::Quantum => {
							checks.push(selections.next().ok_or_else(|| {
								SemanticError::invalid("missing quantum argument")
							})??);
						}
						crate::ssa::linear::CallArgument::Reference { place, .. } => {
							checks.push(Check::Reference(place.clone()));
						}
						crate::ssa::linear::CallArgument::Value(_) => {}
					}
				}
				checks.extend(powers(modifiers));
			}
			_ => {}
		}
		for selection in selections {
			checks.push(selection?);
		}
		let mut take = operation(K::CheckedTake { checks }, op.span);
		let mut put = operation(K::PutHeld, op.span);
		for &(slot, count) in &inputs {
			self.restore(slot)?;
			let width = self.width(slot)?;
			let current = self
				.current
				.get_mut(&slot)
				.ok_or_else(|| SemanticError::invalid("missing checked register"))?;
			take.linear_operands.push(*current);
			let held = self.values.define(LinearType::Held { width, count })?;
			put.linear_operands.push(held.id);
			take.linear_results.push(held);
			let restored = self.values.define(whole(width))?;
			*current = restored.id;
			put.linear_results.push(restored);
		}
		let K::CheckedTake { checks } = &take.kind else {
			return Err(SemanticError::invalid("missing checks"));
		};
		for check in checks {
			if let Check::Selection { register, indices } = check {
				let (slot, _) = inputs
					.get(*register)
					.ok_or_else(|| SemanticError::invalid("missing selection source"))?;
				let width = if indices.is_empty() {
					self.width(*slot)?
				} else {
					1
				};
				let selected = self.values.define(whole(width))?;
				let result = self.values.define(whole(width))?;
				op.linear_operands.push(selected.id);
				take.linear_results.push(selected);
				put.linear_operands.push(result.id);
				op.linear_results.push(result);
			}
		}
		self.instructions.extend([take, op, put]);
		Ok(())
	}
}

fn powers(modifiers: &[GateModifier]) -> impl Iterator<Item = Check> + '_ {
	modifiers.iter().filter_map(|modifier| match modifier {
		GateModifier::Power(value) => Some(Check::Power(*value)),
		_ => None,
	})
}
