//! Hold the power and references resolved at the checked take until its own operation.
//! An unrelated instruction or another take may intervene.
use super::{
	Engine, Instruction, K, Modifiers, QuantumBackend, Registers, Resolved, RuntimeCause, Wires,
	scalar_value,
};
use crate::{
	ssa::{Check, ValueId},
	vm::{execution::classical, repetition::BoundPower},
};
use std::num::NonZeroUsize;

type Result<T, E> = std::result::Result<T, RuntimeCause<E>>;
use RuntimeCause::InvalidVerifiedProgram as invalid;

pub(super) fn width(operands: &[Wires]) -> NonZeroUsize {
	operands
		.iter()
		.map(|wire| wire.width)
		.max()
		.and_then(NonZeroUsize::new)
		.unwrap_or(NonZeroUsize::MIN)
}

impl<B: QuantumBackend> Engine<'_, B> {
	pub(super) fn bind(&self, modifiers: &Modifiers) -> Result<BoundPower, B::Error> {
		BoundPower::bind(modifiers, |id| scalar_value(&self.frame, id))
	}

	fn select(&self, mut wires: Wires, indices: &[ValueId]) -> Result<Wires, B::Error> {
		for &index in indices {
			let lane = scalar_value(&self.frame, index)?
				.to_index(wires.width)
				.map_err(RuntimeCause::Value)?;
			wires = wires.lane(lane);
		}
		Ok(wires)
	}

	pub(super) fn check(
		&self,
		registers: &mut Registers,
		take: &Instruction,
		operation: &Instruction,
		checks: &[Check],
	) -> Result<(), B::Error> {
		registers.forward(take)?;
		let mut results = take.linear_results.iter().skip(take.linear_operands.len());
		let first = results
			.clone()
			.next()
			.ok_or(invalid("checked selection"))?
			.id;
		let mut selected = Vec::with_capacity(results.len());
		let mut references = Vec::with_capacity(
			checks
				.iter()
				.filter(|check| matches!(check, Check::Reference(_)))
				.count(),
		);
		let mut bound = None;
		for check in checks {
			match check {
				Check::Selection { register, indices } => {
					let input = take
						.linear_operands
						.get(*register)
						.ok_or(invalid("selection input"))?;
					let wires = self.select(registers.get(*input)?, indices)?;
					let result = results.next().ok_or(invalid("selection output"))?;
					registers.set(result.id, wires)?;
					selected.push(wires);
				}
				Check::Reference(place) => {
					references.push(classical::resolve_place(
						&self.frame,
						place,
						&self.runnable.verified.program().slots,
					)?);
				}
				Check::Power(_) if bound.is_none() => {
					// The verified power group includes each runtime use in
					// order. Binding its modifiers also visits known factors.
					let (K::Gate { modifiers, .. } | K::Call { modifiers, .. }) = &operation.kind
					else {
						return Err(invalid("power consumer"));
					};
					bound = Some(self.bind(modifiers)?);
				}
				Check::Power(_) => {}
			}
		}
		if let K::Gate { modifiers, .. } = &operation.kind {
			let power = match bound {
				Some(power) => power,
				None => self.bind(modifiers)?,
			};
			// Bounds precede expansion, and expansion precedes alias.
			power.builtin(width(&selected), self.state.remaining())?;
			bound = Some(power);
		}
		selected.sort_unstable_by_key(|w| w.base);
		if selected
			.iter()
			.zip(selected.iter().skip(1))
			.any(|(a, b)| a.range().end > b.base)
		{
			return Err(RuntimeCause::Alias);
		}
		*registers
			.selection(first)
			.ok_or(invalid("checked operation"))? = Resolved {
			power: bound,
			references,
		};
		Ok(())
	}
}
