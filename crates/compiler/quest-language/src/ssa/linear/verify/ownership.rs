//! The live set starts and ends empty at every block. A consumed entry
//! remains marked, so IDs cannot be redefined in this or any later block.
mod checked;
mod operation;
use super::{Program, SemanticError as Error};
use crate::ssa::{
	SlotId, Type,
	linear::{Block, Instruction, InstructionKind as K, LinearId, LinearType, LinearValue},
};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy)]
enum Origin<'a> {
	New,
	Used,
	Order,
	Whole(SlotId),
	Remainder(SlotId, &'a [usize]),
	Element(SlotId, usize),
	Held {
		take: &'a Instruction,
		position: usize,
		slot: SlotId,
	},
	Selected {
		take: &'a Instruction,
		position: usize,
		width: usize,
	},
	Updated {
		take: &'a Instruction,
		position: usize,
	},
}

type Result<T> = std::result::Result<T, Error>;

pub(super) struct Ownership<'a> {
	program: &'a Program,
	// Index the common case directly. Edits can leave gaps. Never grow
	// this table by a candidate's declared ID.
	dense: Vec<Origin<'a>>,
	sparse: BTreeMap<usize, Origin<'a>>,
	live: usize,
	taken: usize,
	groups: usize,
}

impl<'a> Ownership<'a> {
	pub fn new(program: &'a Program, count: usize) -> Self {
		Self {
			program,
			dense: vec![Origin::New; count],
			sparse: BTreeMap::new(),
			live: 0,
			taken: 0,
			groups: 0,
		}
	}

	fn entry(&mut self, id: LinearId) -> Result<&mut Origin<'a>> {
		if id.owner() != self.program.id {
			return Err(Error::invalid("foreign linear ID"));
		}
		Ok(if let Some(place) = self.dense.get_mut(id.index()) {
			place
		} else {
			self.sparse.entry(id.index()).or_insert(Origin::New)
		})
	}
	fn define(&mut self, id: LinearId, origin: Origin<'a>) -> Result<()> {
		let entry = self.entry(id)?;
		if !matches!(entry, Origin::New) {
			return Err(Error::invalid("multiple linear definitions"));
		}
		*entry = origin;
		self.live = self
			.live
			.checked_add(1)
			.ok_or_else(|| Error::budget("linear definition count"))?;
		Ok(())
	}
	fn consume(&mut self, id: LinearId) -> Result<Origin<'a>> {
		let origin = std::mem::replace(self.entry(id)?, Origin::Used);
		if matches!(origin, Origin::New | Origin::Used) {
			return Err(Error::invalid("undefined or already consumed linear value"));
		}
		self.live = self
			.live
			.checked_sub(1)
			.ok_or_else(|| Error::invalid("no live linear definition"))?;
		Ok(origin)
	}
	fn slot_width(&self, id: SlotId) -> Result<usize> {
		let Some(Type::Qubit(width)) = self
			.program
			.slots
			.get(id.index())
			.filter(|slot| slot.id == id)
			.map(|slot| &slot.ty)
		else {
			return Err(Error::invalid("missing quantum slot"));
		};
		Ok(*width)
	}
	fn result(&mut self, def: &LinearValue, origin: Origin<'a>) -> Result<()> {
		let valid = match (origin, &def.ty) {
			(Origin::Order, LinearType::Order) | (Origin::Element(..), LinearType::Qubit) => true,
			(Origin::Whole(slot), ty) => whole(ty, self.slot_width(slot)?),
			(Origin::Remainder(slot, indices), LinearType::Register { width, out }) => {
				*width == self.slot_width(slot)? && out == indices
			}
			_ => false,
		};
		if !valid {
			return Err(Error::invalid(
				"linear definition type does not match its origin",
			));
		}
		self.define(def.id, origin)
	}

	pub fn block(&mut self, block: &'a Block, positions: &[SlotId]) -> Result<()> {
		let region = self
			.program
			.regions
			.get(block.region.index())
			.ok_or_else(|| Error::invalid("missing region"))?;
		let incoming = if region.entry == block.id && region.id == self.program.entry {
			&[]
		} else {
			positions
		};
		let Some((token, arguments)) = block.linear_arguments.split_last() else {
			return Err(Error::invalid("missing block order token"));
		};
		if arguments.len() != incoming.len() {
			return Err(Error::invalid("wrong number of linear block arguments"));
		}
		for (arg, id) in arguments.iter().zip(incoming) {
			self.result(arg, Origin::Whole(*id))?;
		}
		self.result(token, Origin::Order)?;
		let mut inputs = Vec::new();
		for item in &block.instructions {
			inputs.clear();
			for operand in &item.linear_operands {
				inputs.push(self.consume(*operand).map_err(|e| e.at(item.span))?);
			}
			self.instruction(item, &inputs, positions)
				.map_err(|e| e.at(item.span))?;
		}
		let Some((token, outputs)) = block.linear_outputs.split_last() else {
			return Err(Error::invalid("missing outgoing order token"));
		};
		if outputs.len() != positions.len() || !matches!(self.consume(*token)?, Origin::Order) {
			return Err(Error::invalid("invalid linear block exit"));
		}
		for (output, slot) in outputs.iter().zip(positions) {
			if !matches!(self.consume(*output)?, Origin::Whole(id) if id == *slot) {
				return Err(Error::invalid("incomplete or misplaced outgoing register"));
			}
		}
		if self.live != 0 {
			return Err(Error::invalid("dropped linear values"));
		}
		Ok(())
	}

	fn instruction(
		&mut self,
		item: &'a Instruction,
		inputs: &[Origin<'a>],
		positions: &[SlotId],
	) -> Result<()> {
		if let Some(order) = item.order {
			if !matches!(self.consume(order.input)?, Origin::Order) {
				return Err(Error::invalid("invalid order input"));
			}
			self.define(order.output, Origin::Order)?;
		}
		let results = item.linear_results.as_slice();
		match (&item.kind, inputs, results) {
			(K::Allocate { slot }, [], [result]) => {
				let storage = self
					.program
					.slots
					.get(slot.index())
					.ok_or_else(|| Error::invalid("missing allocation slot"))?;
				if storage.reference {
					return Err(Error::invalid("cannot allocate a parameter"));
				}
				self.result(result, Origin::Whole(*slot))
			}
			(K::Take { indices }, [Origin::Whole(slot)], [remaining, qubits @ ..]) => {
				let width = self.slot_width(*slot)?;
				if width == 1
					|| indices.is_empty()
					|| indices.len() != qubits.len()
					|| indices.len() > width
				{
					return Err(Error::invalid("invalid static take signature"));
				}
				self.taken = self
					.taken
					.checked_add(indices.len())
					.ok_or_else(|| Error::budget("static take count"))?;
				let mut seen = HashSet::with_capacity(indices.len());
				self.result(remaining, Origin::Remainder(*slot, indices))?;
				for (&index, qubit) in indices.iter().zip(qubits) {
					if index >= width || !seen.insert(index) {
						return Err(Error::invalid("repeated or out-of-bounds static take"));
					}
					self.result(qubit, Origin::Element(*slot, index))?;
				}
				Ok(())
			}
			(K::Put, [Origin::Remainder(slot, indices), qubits @ ..], [result]) => {
				if qubits.len() != indices.len()
					|| qubits.iter().zip(*indices).any(
						|(qubit, index)| !matches!(qubit, Origin::Element(id, i) if id == slot && i == index),
					) {
					return Err(Error::invalid("put must restore each qubit in take order"));
				}
				self.taken = self
					.taken
					.checked_sub(indices.len())
					.ok_or_else(|| Error::invalid("invalid put count"))?;
				self.result(result, Origin::Whole(*slot))
			}
			(K::CheckedTake { checks }, _, _) => {
				self.groups = self
					.groups
					.checked_add(1)
					.ok_or_else(|| Error::budget("held group count"))?;
				self.checked_take(item, checks, inputs)
			}
			(K::PutHeld, _, _) => {
				self.groups = self
					.groups
					.checked_sub(1)
					.ok_or_else(|| Error::invalid("missing held group"))?;
				self.put_held(inputs, results)
			}
			(
				K::Call { .. }
				| K::Gate { .. }
				| K::Payload { .. }
				| K::Measure
				| K::Reset
				| K::Barrier { .. },
				_,
				_,
			) => {
				self.operation(item, inputs, positions)?;
				if inputs.len() != results.len() {
					return Err(Error::invalid("missing quantum results"));
				}
				if let Some(Origin::Selected { take, .. }) = inputs.first() {
					return self.checked_operation(take, item, inputs);
				}
				for (&origin, def) in inputs.iter().zip(results) {
					if !matches!(origin, Origin::Whole(_) | Origin::Element(..)) {
						return Err(Error::invalid("non-qubit operation input"));
					}
					self.result(def, origin)?;
				}
				Ok(())
			}
			(K::Allocate { .. } | K::Take { .. } | K::Put, _, _) => {
				Err(Error::invalid("malformed take, put or allocation"))
			}
			(_, [], []) => Ok(()),
			_ => Err(Error::invalid("unexpected linear tuple")),
		}
	}
}

const fn whole(ty: &LinearType, width: usize) -> bool {
	if width == 1 {
		return matches!(ty, LinearType::Qubit);
	}
	matches!(ty, LinearType::Register { width: w, out } if *w == width && out.is_empty())
}
