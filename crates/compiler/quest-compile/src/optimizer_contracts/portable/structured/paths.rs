//! Depth travels with each live linear value. A whole register carries only
//! the lanes whose depths differ from the default for untouched elements.
use super::{Depths, Error, K, Layout, Result, add};
use quest_language::ssa::SlotId;
use quest_language::ssa::{Check, Instruction, LinearId, LinearType, LinearValue};
use std::collections::BTreeMap;

#[derive(Default)]
struct Lanes {
	base: Depths,
	elements: BTreeMap<usize, Depths>,
	// Operand position in a take, then the selected element, if any.
	position: (usize, Option<usize>),
}

impl Lanes {
	fn lane(&self, index: usize) -> Depths {
		self.elements.get(&index).copied().unwrap_or(self.base)
	}
}

#[derive(Default)]
pub(super) struct Paths {
	values: BTreeMap<LinearId, Lanes>,
	bits: BTreeMap<(SlotId, usize), Depths>,
	pub maximum: Depths,
	barrier: Depths,
}

impl Paths {
	fn consume(&mut self, id: LinearId) -> Result<Lanes> {
		self.values.remove(&id).ok_or(Error::InvalidId)
	}

	pub fn forward(&mut self, inputs: &[LinearId], outputs: &[LinearValue]) -> Result<()> {
		for (&id, result) in inputs.iter().zip(outputs) {
			if result.ty != LinearType::Order {
				let value = self.consume(id)?;
				self.values.insert(result.id, value);
			}
		}
		Ok(())
	}

	// Administrative steps move values without adding a layer.
	pub fn transport<R, M>(
		&mut self,
		item: &Instruction<R, M>,
		layout: &Layout<'_, R>,
	) -> Result<bool> {
		match &item.kind {
			K::Allocate { .. } => self.allocate(item)?,
			K::Take { indices } => self.take(item, indices)?,
			K::Put | K::PutHeld => self.put(item)?,
			K::CheckedTake { checks } => return self.checked_take(item, checks, layout),
			_ => {}
		}
		Ok(true)
	}

	fn allocate<R, M>(&mut self, item: &Instruction<R, M>) -> Result<()> {
		let value = item.linear_results.first().ok_or(Error::InvalidId)?;
		self.values.insert(value.id, Lanes::default());
		Ok(())
	}

	fn select(
		&mut self,
		input: LinearId,
		output: LinearId,
		position: (usize, Option<usize>),
	) -> Result<()> {
		let register = self.values.get_mut(&input).ok_or(Error::InvalidId)?;
		let mut selected = if let Some(index) = position.1 {
			Lanes {
				base: register.lane(index),
				..Lanes::default()
			}
		} else {
			std::mem::take(register)
		};
		selected.position = position;
		self.values.insert(output, selected);
		Ok(())
	}

	fn take<R, M>(&mut self, item: &Instruction<R, M>, indices: &[usize]) -> Result<()> {
		let [remaining, qubits @ ..] = item.linear_results.as_slice() else {
			return Err(Error::InvalidId);
		};
		self.forward(&item.linear_operands, &item.linear_results)?;
		for (qubit, &index) in qubits.iter().zip(indices) {
			self.select(remaining.id, qubit.id, (0, Some(index)))?;
		}
		Ok(())
	}

	// The runtime check stays in the graph. Known indices still identify
	// lanes for scoring. An unresolved selection leaves depths unknown.
	fn checked_take<R, M>(
		&mut self,
		item: &Instruction<R, M>,
		checks: &[Check],
		layout: &Layout<'_, R>,
	) -> Result<bool> {
		let (held, selected) = item
			.linear_results
			.split_at_checked(item.linear_operands.len())
			.ok_or(Error::InvalidId)?;
		self.forward(&item.linear_operands, held)?;
		let mut outputs = selected.iter();
		for check in checks {
			let Check::Selection { register, indices } = check else {
				continue;
			};
			let input = held.get(*register).ok_or(Error::InvalidId)?;
			let LinearType::Held { width, .. } = input.ty else {
				return Err(Error::InvalidId);
			};
			let lane = match indices.as_slice() {
				[] => None,
				[id] => {
					let Some(index) = layout
						.constants
						.get(id)
						.and_then(|value| value.to_index(width).ok())
					else {
						return Ok(false);
					};
					(width > 1).then_some(index)
				}
				_ => return Ok(false),
			};
			let result = outputs.next().ok_or(Error::InvalidId)?;
			self.select(input.id, result.id, (*register, lane))?;
		}
		Ok(true)
	}

	fn put<R, M>(&mut self, item: &Instruction<R, M>) -> Result<()> {
		let (remainders, selected) = item
			.linear_operands
			.split_at_checked(item.linear_results.len())
			.ok_or(Error::InvalidId)?;
		self.forward(remainders, &item.linear_results)?;
		for &id in selected {
			let mut value = self.consume(id)?;
			let (position, lane) = std::mem::take(&mut value.position);
			let result = item.linear_results.get(position).ok_or(Error::InvalidId)?;
			if let Some(index) = lane {
				let register = self.values.get_mut(&result.id).ok_or(Error::InvalidId)?;
				register.elements.insert(index, value.base);
			} else {
				self.values.insert(result.id, value);
			}
		}
		Ok(())
	}

	// Each stored exception to the base depth is visited at most once
	// by a joint operation. All lanes leave it at the same depth.
	pub fn joint<R, M>(&mut self, item: &Instruction<R, M>) -> Result<()> {
		let all = matches!(item.kind, K::Barrier { all: true });
		let mut previous = if all { self.barrier } else { Depths::default() };
		for id in &item.linear_operands {
			let value = self.values.get(id).ok_or(Error::InvalidId)?;
			previous = value
				.elements
				.values()
				.copied()
				.fold(previous.merge(value.base), Depths::merge);
		}
		let end = Depths {
			all: add(previous.all, 1)?,
			t: previous.t,
		};
		for (&id, result) in item.linear_operands.iter().zip(&item.linear_results) {
			let value = self.consume(id)?;
			self.values.insert(
				result.id,
				Lanes {
					base: end,
					position: value.position,
					..Lanes::default()
				},
			);
		}
		// Consecutive bare barriers also join when the program has no qubits.
		if all {
			self.barrier = end;
		}
		self.maximum = self.maximum.merge(end);
		Ok(())
	}

	pub fn broadcast<R, M>(
		&mut self,
		item: &Instruction<R, M>,
		lanes: usize,
		is_t: bool,
		bit: Option<(SlotId, usize)>,
	) -> Result<()> {
		self.forward(&item.linear_operands, &item.linear_results)?;
		// Each scalar result is the input to the next lane. A register
		// result updates only the addressed element on that iteration.
		for lane in 0..lanes {
			let destination = if let Some((slot, index)) = bit {
				Some((slot, index.checked_add(lane).ok_or(Error::InvalidId)?))
			} else {
				None
			};
			let mut previous = destination
				.and_then(|key| self.bits.get(&key))
				.copied()
				.unwrap_or_default();
			for result in &item.linear_results {
				let value = self.values.get(&result.id).ok_or(Error::InvalidId)?;
				previous = previous.merge(value.lane(lane));
			}
			let end = Depths {
				all: add(previous.all, 1)?,
				t: add(previous.t, u64::from(is_t))?,
			};
			for result in &item.linear_results {
				let value = self.values.get_mut(&result.id).ok_or(Error::InvalidId)?;
				if result.ty == LinearType::Qubit {
					value.base = end;
				} else {
					value.elements.insert(lane, end);
				}
			}
			if let Some(key) = destination {
				self.bits.insert(key, end);
			}
			self.maximum = self.maximum.merge(end);
		}
		Ok(())
	}
}
