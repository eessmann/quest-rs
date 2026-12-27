//! Follow definitions in one verified block. Held values identify the
//! registers restored by a put. Checked selections never expose wires.
use super::{
	BTreeMap, Block, Instruction, K, LinearId, ResolvedGate, Result, SlotId, ValueId, Wire, exact,
	ssa,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Position {
	Slot(SlotId),
	Element(Wire),
	Held(SlotId),
}

pub trait Modifiers {
	fn cost(&self) -> usize;
	fn controls(&self) -> Option<(Vec<bool>, bool)>;
	fn explicit(controls: &[bool], inverse: bool) -> Self;
}
impl Modifiers for Vec<ssa::GateModifier> {
	fn cost(&self) -> usize {
		self.len()
	}
	fn controls(&self) -> Option<(Vec<bool>, bool)> {
		exact::normalize(self)
	}
	fn explicit(controls: &[bool], inverse: bool) -> Self {
		controls
			.iter()
			.map(|&positive| ssa::GateModifier::Control { positive, count: 1 })
			.chain(inverse.then_some(ssa::GateModifier::Inverse))
			.collect()
	}
}

pub enum Item {
	Gate(ResolvedGate),
	/// A builtin still has a source occurrence when its operands, angle
	/// or repetition exclude it from a static replacement.
	#[cfg_attr(
		not(any(test, feature = "workers", feature = "synthesis")),
		expect(dead_code, reason = "explicit synthesis reports unresolved rotations")
	)]
	Unbound {
		gate: super::GateKind,
		span: Option<super::SourceSpan>,
	},
	Constant,
	Wiring,
	Boundary,
}

pub struct View<'a, R = ssa::RegionId> {
	slots: &'a [ssa::Slot<R>],
	pub(super) positions: BTreeMap<LinearId, Position>,
	pub(super) items: Vec<(bool, Item)>,
	/// A scalar binding block alone does not establish source coverage.
	pub source_definition: Option<ssa::BlockId>,
}

impl<'a, R> View<'a, R> {
	pub(super) const fn new(slots: &'a [ssa::Slot<R>]) -> Self {
		Self {
			slots,
			positions: BTreeMap::new(),
			items: Vec::new(),
			source_definition: None,
		}
	}

	pub(super) fn inputs<M>(&mut self, block: &Block<R, M>, slots: impl Iterator<Item = SlotId>) {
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
		match &self.items.get(position)?.1 {
			Item::Gate(gate) => Some(gate),
			_ => None,
		}
	}

	/// A source-only checkpoint can separate adjacent current instructions.
	/// Emit the boundary before the instruction without renumbering either gate.
	pub fn items(&self) -> impl Iterator<Item = (usize, &Item)> {
		self.items
			.iter()
			.enumerate()
			.flat_map(|(position, (split, item))| {
				split
					.then_some((position, &Item::Boundary))
					.into_iter()
					.chain(std::iter::once((position, item)))
			})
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

	pub(super) fn record<M: Modifiers>(
		&mut self,
		position: usize,
		op: &Instruction<R, M>,
		constants: &BTreeMap<ValueId, u64>,
	) -> Result<()> {
		self.items.push((
			false,
			match op.kind {
				K::Take { .. } | K::Put => Item::Wiring,
				K::Constant(_) => Item::Constant,
				K::Gate { gate, .. } => self.resolve(position, op, constants).map_or(
					Item::Unbound {
						gate,
						span: op.span,
					},
					Item::Gate,
				),
				_ => Item::Boundary,
			},
		));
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

	fn resolve<M: Modifiers>(
		&self,
		position: usize,
		op: &Instruction<R, M>,
		constants: &BTreeMap<ValueId, u64>,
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
		ResolvedGate::resolve(
			position,
			*gate,
			op.span,
			modifiers.controls()?,
			wires,
			arguments.clone(),
			constants,
		)
	}
}

impl ResolvedGate {
	pub(super) fn resolve(
		origin: usize,
		kind: super::GateKind,
		span: Option<super::SourceSpan>,
		(mut controls, adjoint): (Vec<bool>, bool),
		wires: Vec<Wire>,
		arguments: Vec<ValueId>,
		constants: &BTreeMap<ValueId, u64>,
	) -> Option<Self> {
		let parameters = arguments
			.iter()
			.map(|id| constants.get(id).copied())
			.collect::<Option<Vec<_>>>()?;
		controls.extend(std::iter::repeat_n(
			true,
			kind.definition().intrinsic_controls,
		));
		let (gate, inverse) = exact::canonical(kind, adjoint);
		Some(Self {
			origin,
			original: Some((kind, adjoint)),
			gate,
			arguments,
			parameters,
			wires,
			controls,
			inverse,
			span,
		})
	}

	pub(super) fn emission(&self) -> Result<(super::GateKind, bool, &[bool])> {
		let Some((kind, adjoint)) = self.original else {
			return Ok((self.gate, self.inverse, &self.controls));
		};
		let count = self
			.controls
			.len()
			.checked_sub(kind.definition().intrinsic_controls)
			.ok_or(crate::Error::InvalidId)?;
		let (explicit, implicit) = self.controls.split_at(count);
		if implicit.contains(&false) || exact::canonical(kind, adjoint) != (self.gate, self.inverse)
		{
			return Err(crate::Error::InvalidId.into());
		}
		Ok((kind, adjoint, explicit))
	}
}
