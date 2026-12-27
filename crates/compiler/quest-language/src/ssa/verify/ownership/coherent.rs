//! Inline bodies use the same linear namespace as ordinary blocks.
use super::{Error, Origin, Ownership, Result, SlotId, Type};
use crate::{
	semantic::{CompileLimits, retained::sum},
	ssa::{
		CoherentBody, CoherentOperation, RoutineId,
		bindings::{Action, Site},
		verify::resources,
	},
};

impl Ownership<'_, RoutineId> {
	pub(in crate::ssa::verify) fn coherent(
		&mut self,
		parameters: &[SlotId],
		body: &CoherentBody,
		remaining: &mut CompileLimits,
	) -> Result<Vec<usize>> {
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
		let mut positions = wire_slots(body, arguments.len(), remaining)?;
		for (argument, slot) in arguments.iter().zip(wires.clone()) {
			positions.push(slot.index());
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
		// Compare against live linear origins, independent of the producer's
		// mapping. The separate checkpoint verifier checks total coverage.
		let mut source = body
			.bindings
			.and_then(|id| self.program.candidate.source.get(id.index()))
			.and_then(Option::as_ref)
			.into_iter()
			.flat_map(|record| &record.path)
			.flat_map(|block| &block.steps)
			.filter_map(|step| match &step.action {
				Action::Quantum {
					site: Site::Operation(_),
					operands,
					..
				} => Some(operands),
				_ => None,
			});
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
				positions.push(slot.index());
			}
			if let Some(operands) = source.next() {
				let prefix = if matches!(item.operation, CoherentOperation::Gate { .. }) {
					item.modifiers.controls.len()
				} else {
					0
				};
				let Some((controls, rest)) = operands.split_at_checked(prefix) else {
					return Err(Error::invalid("missing source controls").at(item.span));
				};
				if rest
					.iter()
					.chain(controls)
					.map(|p| p.slot)
					.ne(inputs.iter().copied())
				{
					return Err(Error::invalid("misplaced source operand").at(item.span));
				}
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
		Ok(positions)
	}
}

// A wire keeps its original slot in either direction. Retain that
// fact once per formal and operand, independent of sparse linear IDs.
fn wire_slots(
	body: &CoherentBody,
	formals: usize,
	remaining: &mut CompileLimits,
) -> Result<Vec<usize>> {
	let count = body
		.instructions
		.iter()
		.try_fold(formals, |n, item| sum([n, item.linear_operands.len()]))?;
	resources::reserve(count, remaining)
}
