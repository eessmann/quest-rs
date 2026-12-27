//! Inline bodies use the same linear namespace as ordinary blocks.
use super::{Error, Origin, Ownership, Result, SlotId, Type};
use crate::{
	semantic::CompileLimits,
	ssa::{CoherentBody, RoutineId, verify::resources},
};

impl Ownership<'_, RoutineId> {
	pub(in crate::ssa::verify) fn coherent(
		&mut self,
		parameters: &[SlotId],
		body: &CoherentBody,
		remaining: &mut CompileLimits,
	) -> Result<()> {
		let Some((order, arguments)) = body.linear_arguments.split_last() else {
			return Err(Error::invalid("missing coherent order token"));
		};
		let Some((outgoing, outputs)) = body.linear_outputs.split_last() else {
			return Err(Error::invalid("missing coherent return token"));
		};
		let slots = self.program.slots;
		let wires = parameters.iter().copied().filter(|id| {
			matches!(
				slots.get(id.index()).map(|slot| &slot.ty),
				Some(Type::Qubit(1))
			)
		});
		if arguments.len() != wires.clone().count() || outputs.len() != arguments.len() {
			return Err(Error::invalid(
				"coherent wire count does not match signature",
			));
		}
		for (argument, slot) in arguments.iter().zip(wires.clone()) {
			self.result(argument, Origin::Whole(slot))?;
		}
		self.result(order, Origin::Order)?;
		let width = body
			.instructions
			.iter()
			.map(|item| item.linear_operands.len())
			.max()
			.unwrap_or(0);
		let mut inputs = resources::reserve(width, remaining)?;
		for item in &body.instructions {
			if item.linear_operands.len() != item.linear_results.len() {
				return Err(
					Error::invalid("coherent operation must preserve all wire positions")
						.at(item.span),
				);
			}
			// No result of this instruction is live at any of its inputs.
			inputs.clear();
			for &id in &item.linear_operands {
				let Origin::Whole(slot) = self.consume(id).map_err(|error| error.at(item.span))?
				else {
					return Err(Error::invalid("expected a coherent qubit").at(item.span));
				};
				inputs.push(slot);
			}
			for (&slot, result) in inputs.iter().zip(&item.linear_results) {
				self.result(result, Origin::Whole(slot))
					.map_err(|error| error.at(item.span))?;
			}
		}
		if order.id != *outgoing || !matches!(self.consume(*outgoing)?, Origin::Order) {
			return Err(Error::invalid("coherent operation changed the order token"));
		}
		for (output, slot) in outputs.iter().zip(wires) {
			if !matches!(self.consume(*output)?, Origin::Whole(id) if id == slot) {
				return Err(Error::invalid("misplaced outgoing coherent wire"));
			}
		}
		if self.live != 0 {
			return Err(Error::invalid("dropped coherent wire"));
		}
		Ok(())
	}
}
