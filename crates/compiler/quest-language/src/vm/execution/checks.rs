//! One bounds pass in source order, then one disjointness check on physical
//! intervals. Held values remain valid even across a call.
use super::super::{Frame, QuantumBackend, RuntimeCause, VmResult, scalar_value};
use super::{Engine, K, registers::Registers};
use crate::ssa::{Check, Instruction, ValueId};

impl<B: QuantumBackend> Engine<'_, B> {
	pub(super) fn transport(
		&self,
		item: &Instruction,
		registers: &mut Registers,
	) -> VmResult<(), B::Error> {
		transport(&self.allocation, item, registers).map_err(|c| self.fault(c))
	}

	pub(super) fn power(&self, frame: &Frame, id: ValueId) -> VmResult<i128, B::Error> {
		scalar_value(frame, id)
			.and_then(|value| value.to_i128().map_err(RuntimeCause::Value))
			.map_err(|c| self.fault(c))
	}

	pub(super) fn magnitude(&self, power: i128) -> VmResult<usize, B::Error> {
		usize::try_from(power.unsigned_abs()).map_err(|_| self.fault(RuntimeCause::StepLimit))
	}

	pub(super) fn check(
		&self,
		frame: &Frame,
		registers: &mut Registers,
		take: &Instruction,
		operation: &Instruction,
		checks: &[Check],
	) -> VmResult<(), B::Error> {
		self.transport(take, registers)?;
		let mut results = take.linear_results.iter().skip(take.linear_operands.len());
		let mut selected = Vec::with_capacity(results.len());
		let mut product = 1i128;
		let mut steps = 1;
		let mut checks = checks.iter().peekable();
		while let Some(check) = checks.next() {
			match check {
				Check::Selection { register, indices } => {
					let id = take
						.linear_operands
						.get(*register)
						.ok_or_else(|| self.invalid("selection input"))?;
					let mut wires = registers.get(*id).map_err(|c| self.fault(c))?;
					for &index in indices {
						let lane = scalar_value(frame, index)
							.and_then(|value| {
								value.to_index(wires.width).map_err(RuntimeCause::Value)
							})
							.map_err(|c| self.fault(c))?;
						wires = wires.lane(lane);
					}
					let result = results
						.next()
						.ok_or_else(|| self.invalid("selection result"))?;
					selected.push((result.id, wires));
				}
				Check::Power(id) => {
					product = product
						.checked_mul(self.power(frame, *id)?)
						.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
					if !matches!(checks.peek(), Some(Check::Power(_))) {
						steps = self.magnitude(product)?;
					}
				}
				Check::Reference(place) => {
					self.resolve_place(frame, place)?;
				}
			}
		}
		// Bounds precede the builtin expansion limit. The actual dispatch
		// charge still belongs to the operation, including prepared replay.
		if matches!(operation.kind, K::Gate { .. }) {
			let width = selected.iter().map(|(_, w)| w.width).max().unwrap_or(1);
			if steps
				.checked_mul(width)
				.is_none_or(|n| n > self.limits.steps.saturating_sub(self.steps))
			{
				return Err(self.fault(RuntimeCause::StepLimit));
			}
		}
		selected.sort_unstable_by_key(|(_, w)| w.base);
		if selected
			.iter()
			.zip(selected.iter().skip(1))
			.any(|((_, a), (_, b))| a.range().end > b.base)
		{
			return Err(self.fault(RuntimeCause::Alias));
		}
		for (id, wires) in selected {
			registers.set(id, wires).map_err(|c| self.fault(c))?;
		}
		Ok(())
	}
}

pub(in crate::vm) fn transport<R, M, E>(
	allocation: &[super::Wires],
	item: &Instruction<R, M>,
	registers: &mut Registers,
) -> Result<(), RuntimeCause<E>> {
	match &item.kind {
		K::Allocate { slot } => {
			let result = item
				.linear_results
				.first()
				.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("allocation result"))?;
			let wires = allocation
				.get(slot.index())
				.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("allocation slot"))?;
			registers.set(result.id, *wires)
		}
		K::Take { indices } => {
			let input = item
				.linear_operands
				.first()
				.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("take operand"))?;
			let wires = registers.get(*input)?;
			let (remainder, selected) = item
				.linear_results
				.split_first()
				.ok_or_else(|| RuntimeCause::InvalidVerifiedProgram("take remainder"))?;
			registers.set(remainder.id, wires)?;
			for (&index, result) in indices.iter().zip(selected) {
				registers.set(result.id, wires.lane(index))?;
			}
			Ok(())
		}
		_ => registers.forward(item),
	}
}
