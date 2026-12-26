//! Follow definitions in one verified block. Held values identify the
//! registers restored by a put. Checked selections never expose wires.
use super::{
	BTreeMap, Block, Instruction, K, LinearId, ResolvedGate, Result, ScalarValue, SlotId, ValueId,
	Wire, exact, ssa,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Position {
	Slot(SlotId),
	Element(Wire),
	Held(SlotId),
}

pub struct View<'a> {
	slots: &'a [ssa::Slot],
	pub(super) positions: BTreeMap<LinearId, Position>,
	gates: BTreeMap<usize, ResolvedGate>,
}

impl<'a> View<'a> {
	pub(super) const fn new(slots: &'a [ssa::Slot]) -> Self {
		Self {
			slots,
			positions: BTreeMap::new(),
			gates: BTreeMap::new(),
		}
	}

	pub(super) fn inputs(&mut self, block: &Block, slots: impl Iterator<Item = SlotId>) {
		self.positions.extend(
			block
				.linear_arguments
				.iter()
				.zip(slots)
				.map(|(arg, slot)| (arg.id, Position::Slot(slot))),
		);
	}

	/// Stable origins for effect comparison. Checked selections remain opaque
	/// to gate resolution and are identified by their checked group.
	pub fn origin(&self, id: LinearId) -> Option<(SlotId, Option<usize>)> {
		match *self.positions.get(&id)? {
			Position::Slot(slot) => Some((slot, None)),
			Position::Element(wire) => Some((wire.slot, Some(wire.index))),
			Position::Held(_) => None,
		}
	}

	pub fn wire(&self, id: LinearId) -> Option<Wire> {
		let wire = match *self.positions.get(&id)? {
			Position::Element(wire) => wire,
			Position::Slot(slot) if self.slots.get(slot.index())?.ty == ssa::Type::Qubit(1) => {
				Wire { slot, index: 0 }
			}
			_ => return None,
		};
		let slot = self.slots.get(wire.slot.index())?;
		(!slot.reference
			|| (slot.interface == ssa::Interface::Parameter
				&& slot.mutable
				&& slot.ty == ssa::Type::Qubit(1)))
		.then_some(wire)
	}

	pub fn gate(&self, position: usize) -> Option<&ResolvedGate> {
		self.gates.get(&position)
	}

	pub(super) fn key(&self, wire: Wire) -> Position {
		if self
			.slots
			.get(wire.slot.index())
			.is_some_and(|slot| slot.ty == ssa::Type::Qubit(1))
		{
			Position::Slot(wire.slot)
		} else {
			Position::Element(wire)
		}
	}

	pub(super) fn width(&self, slot: SlotId) -> Result<usize> {
		match self.slots.get(slot.index()).map(|s| &s.ty) {
			Some(ssa::Type::Qubit(width)) => Ok(*width),
			_ => Err(crate::Error::InvalidId.into()),
		}
	}

	pub(super) fn record(
		&mut self,
		position: usize,
		op: &Instruction,
		constants: &BTreeMap<ValueId, ScalarValue>,
	) -> Result<()> {
		if let Some(gate) = self.resolve(op, constants) {
			self.gates.insert(position, gate);
		}
		let mut defs = op.linear_results.iter().map(|v| v.id);
		match &op.kind {
			K::Allocate { slot } => {
				self.positions.insert(
					defs.next().ok_or(crate::Error::InvalidId)?,
					Position::Slot(*slot),
				);
			}
			K::Take { indices } => {
				let input = op.linear_operands.first().ok_or(crate::Error::InvalidId)?;
				let Some(&Position::Slot(slot)) = self.positions.get(input) else {
					return Err(crate::Error::InvalidId.into());
				};
				self.positions.insert(
					defs.next().ok_or(crate::Error::InvalidId)?,
					Position::Slot(slot),
				);
				self.positions.extend(
					defs.zip(indices)
						.map(|(id, &index)| (id, Position::Element(Wire { slot, index }))),
				);
			}
			_ => {
				// Put and PutHeld restore their leading remainder positions.
				// All physical operations preserve operand order, including swaps.
				for (&input, id) in op.linear_operands.iter().zip(defs) {
					let Some(&origin) = self.positions.get(&input) else {
						continue;
					};
					let output = match (&op.kind, origin) {
						(K::CheckedTake { .. }, Position::Slot(slot)) => Position::Held(slot),
						(K::PutHeld, Position::Held(slot)) => Position::Slot(slot),
						_ => origin,
					};
					self.positions.insert(id, output);
				}
			}
		}
		Ok(())
	}

	fn resolve(
		&self,
		op: &Instruction,
		constants: &BTreeMap<ValueId, ScalarValue>,
	) -> Option<ResolvedGate> {
		let K::Gate {
			gate,
			arguments,
			modifiers,
		} = &op.kind
		else {
			return None;
		};
		let wires = op
			.linear_operands
			.iter()
			.map(|&id| self.wire(id))
			.collect::<Option<Vec<_>>>()?;
		let parameters = arguments
			.iter()
			.map(|id| {
				constants
					.get(id)?
					.to_f64()
					.ok()
					.filter(|v| v.is_finite())
					.map(f64::to_bits)
			})
			.collect::<Option<Vec<_>>>()?;
		let (gate, controls, inverse) = exact::normalize(*gate, modifiers)?;
		Some(ResolvedGate {
			gate,
			arguments: arguments.clone(),
			parameters,
			wires,
			controls,
			inverse,
			span: op.span,
		})
	}
}
