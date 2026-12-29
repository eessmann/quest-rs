//! Hold the power and references resolved at the checked take until its own operation.
//! An unrelated instruction or another take may intervene.
use super::{
	Engine, Instruction, K, Modifiers, Registers, RuntimeCause, Scratch, Wires, scalar_value,
};
use crate::{
	ssa::{Check, ValueId},
	vm::{execution::classical, repetition::BoundPower},
};
use std::num::NonZeroUsize;

type Result<T, E> = std::result::Result<T, RuntimeCause<E>>;
use RuntimeCause::InvalidVerifiedProgram as invalid;

pub(super) fn width(operands: impl Iterator<Item = Wires>) -> NonZeroUsize {
	operands
		.map(|wire| wire.width)
		.max()
		.and_then(NonZeroUsize::new)
		.unwrap_or(NonZeroUsize::MIN)
}

impl<'a, B: super::Mode<'a>> Engine<'a, '_, B> {
	pub(super) fn bind(&self, modifiers: &Modifiers) -> Result<BoundPower, B::Error> {
		BoundPower::bind(modifiers, |id| scalar_value(self.frame, id))
	}
}

fn select<E>(frame: &super::Frame, mut wires: Wires, indices: &[ValueId]) -> Result<Wires, E> {
	for &index in indices {
		let lane = scalar_value(frame, index)?
			.to_index(wires.width)
			.map_err(RuntimeCause::Value)?;
		wires = wires.lane(lane);
	}
	Ok(wires)
}

impl Scratch {
	pub(super) fn check<E>(
		&mut self,
		frame: &super::Frame,
		table: &crate::ssa::RoutineProgram,
		remaining: Option<usize>,
		registers: &mut Registers,
		take: &Instruction,
		operation: &Instruction,
	) -> Result<(), E> {
		let K::CheckedTake { checks } = &take.kind else {
			return Err(invalid("checked group"));
		};
		registers.forward(take)?;
		let mut results = take.linear_results.iter().skip(take.linear_operands.len());
		let first = results
			.clone()
			.next()
			.ok_or(invalid("checked selection"))?
			.id;
		let selected = &mut self.wires;
		selected.0.clear();
		// Ownership requires every unrelated group to be restored before
		// any call. Only one outstanding group can therefore hold references.
		if checks
			.iter()
			.any(|check| matches!(check, Check::Reference(_)))
		{
			self.references.clear();
		}
		let mut bound = None;
		for check in checks {
			match check {
				Check::Selection { register, indices } => {
					let input = take
						.linear_operands
						.get(*register)
						.ok_or(invalid("selection input"))?;
					let wires = select(frame, registers.get(*input)?, indices)?;
					let result = results.next().ok_or(invalid("selection output"))?;
					registers.set(result.id, wires)?;
					selected.push(wires);
				}
				Check::Reference(place) => {
					self.references
						.push(classical::resolve_place(frame, place, &table.slots)?);
				}
				Check::Power(_) if bound.is_none() => {
					// The verified power group includes each runtime use in
					// order. Binding its modifiers also visits known factors.
					let (K::Gate { modifiers, .. } | K::Call { modifiers, .. }) = &operation.kind
					else {
						return Err(invalid("power consumer"));
					};
					bound = Some(BoundPower::bind(modifiers, |id| scalar_value(frame, id))?);
				}
				Check::Power(_) => {}
			}
		}
		if let K::Gate { modifiers, .. } = &operation.kind {
			let power = match bound {
				Some(power) => power,
				None => BoundPower::bind(modifiers, |id| scalar_value(frame, id))?,
			};
			// Bounds precede expansion, and expansion precedes alias.
			if let Some(remaining) = remaining {
				power.builtin(width(selected.intervals()), remaining)?;
			}
			bound = Some(power);
		}
		if remaining.is_none() {
			return registers.hold(first, bound);
		}
		selected
			.0
			.as_chunks_mut::<2>()
			.0
			.sort_unstable_by_key(|&[base, _]| base);
		if selected
			.intervals()
			.zip(selected.intervals().skip(1))
			.any(|(a, b)| a.range().end > b.base)
		{
			return Err(RuntimeCause::Alias);
		}
		registers.hold(first, bound)
	}
}
