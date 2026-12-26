//! Validate region signatures, captures, slot owners and unique initializers.
use crate::{
	semantic::SemanticError,
	ssa::{Interface, Type, linear::InstructionKind as K},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn verify(context: &super::Context<'_>) -> Result<(), SemanticError> {
	let program = context.program;
	let mut initializers = BTreeSet::new();
	let mut payloads = BTreeMap::new();
	let mut captures = BTreeMap::new();
	regions(context)?;
	slots(program)?;
	for block in &program.blocks {
		if block
			.arguments
			.iter()
			.skip(1)
			.any(|value| !matches!(value.ty, Type::Scalar(_)))
		{
			return Err(SemanticError::invalid("non-scalar promoted block argument"));
		}
		for item in &block.instructions {
			match &item.kind {
				K::Capture { index, ty } => {
					if captures.insert(*index, ty).is_some_and(|prior| prior != ty) {
						return Err(
							SemanticError::invalid("conflicting capture types").at(item.span)
						);
					}
				}
				K::Payload { capture } => {
					let width = item.linear_operands.len();
					if payloads
						.insert(*capture, width)
						.is_some_and(|prior| prior != width)
					{
						return Err(
							SemanticError::invalid("conflicting payload widths").at(item.span)
						);
					}
				}
				K::Store {
					place,
					initializing,
					..
				} => {
					let slot = program
						.slots
						.get(place.slot.index())
						.ok_or_else(|| SemanticError::invalid("missing store interface"))?;
					if slot.interface == Interface::Input {
						return Err(SemanticError::invalid("store to input interface"));
					}
					if *initializing {
						if !place.indices.is_empty() || slot.interface == Interface::Parameter {
							return Err(SemanticError::invalid("invalid storage initialization"));
						}
						register(&mut initializers, place.slot)?;
					}
				}
				K::Allocate { slot, .. } => {
					let entry = program
						.regions
						.get(program.entry.index())
						.ok_or_else(|| SemanticError::invalid("entry region missing"))?
						.entry;
					if block.id != entry {
						return Err(SemanticError::invalid(
							"quantum allocations require the entry block",
						));
					}
					register(&mut initializers, *slot)?;
				}
				K::AllocateArray { slot, .. } | K::Input { slot, .. } => {
					register(&mut initializers, *slot)?;
				}
				_ => {}
			}
		}
	}
	Ok(())
}
fn register(
	initializers: &mut BTreeSet<crate::ssa::SlotId>,
	slot: crate::ssa::SlotId,
) -> Result<(), SemanticError> {
	if !initializers.insert(slot) {
		return Err(SemanticError::invalid(
			"multiple initialization sites for one storage slot",
		));
	}
	Ok(())
}

fn regions(context: &super::Context<'_>) -> Result<(), SemanticError> {
	let program = context.program;
	// Definition collection has already checked each parameter owner.
	let mut oracles = BTreeMap::new();
	let mut parameters = program
		.slots
		.iter()
		.filter(|slot| slot.interface == Interface::Parameter)
		.map(|slot| slot.id)
		.collect::<BTreeSet<_>>();
	for (region, blocks) in program.regions.iter().zip(&context.blocks) {
		if region.gate
			&& region.parameters.iter().any(|id| {
				program
					.slots
					.get(id.index())
					.is_none_or(|slot| !matches!(slot.ty, Type::Qubit(1) | Type::Scalar(_)))
			}) {
			return Err(SemanticError::invalid("gate parameters must be scalar"));
		}
		if region.terminal_fused && region.oracle.is_none() {
			return Err(SemanticError::invalid(
				"only a synthetic oracle can be target-fused",
			));
		}
		if let Some(oracle) = &region.oracle {
			let width = region.parameters.len();
			if oracles
				.insert(oracle.index(), width)
				.is_some_and(|prior| prior != width)
			{
				return Err(SemanticError::invalid("conflicting oracle widths"));
			}
			if !region.gate
				|| region.id == program.entry
				|| region.parameters.is_empty()
				|| blocks.len() != 1
				|| program
					.blocks
					.get(region.entry.index())
					.is_none_or(|block| !block.instructions.is_empty())
				|| region.parameters.iter().any(|id| {
					program
						.slots
						.get(id.index())
						.is_none_or(|slot| slot.ty != Type::Qubit(1))
				}) {
				return Err(SemanticError::invalid(
					"oracle requires an empty coherent region with a fixed qubit signature",
				));
			}
		}

		if region.id == program.entry
			&& (region.gate || !region.parameters.is_empty() || region.result != Type::Void)
		{
			return Err(SemanticError::invalid(
				"program entry must be a parameterless void mixed region",
			));
		}
		let entry = program
			.blocks
			.get(region.entry.index())
			.ok_or_else(|| SemanticError::invalid("missing function entry"))?;
		if !entry.predecessors.is_empty() || entry.arguments.len() != 1 {
			return Err(SemanticError::invalid(
				"function entry has invalid predecessors or arguments",
			));
		}
		if region.result != Type::Void {
			crate::semantic::storage_size(&region.result)?;
		}
		if matches!(region.result, Type::Memory | Type::Qubit(_))
			|| (region.gate && region.result != Type::Void)
		{
			return Err(SemanticError::invalid("invalid function result interface"));
		}
		if region.parameters.iter().any(|id| !parameters.remove(id)) {
			return Err(SemanticError::invalid("repeated parameter"));
		}
	}
	if !parameters.is_empty() {
		return Err(SemanticError::invalid("unlisted parameter"));
	}
	Ok(())
}

fn slots(program: &crate::ssa::linear::Program) -> Result<(), SemanticError> {
	let mut interface_names = BTreeSet::new();
	for slot in &program.slots {
		if matches!(slot.interface, Interface::Input | Interface::Output)
			&& !interface_names.insert(&slot.name)
		{
			return Err(SemanticError::invalid("duplicate named program interface"));
		}
		if matches!(slot.ty, Type::Qubit(_))
			&& (!slot.mutable
				|| slot.ty == Type::Qubit(0)
				|| (!slot.reference
					&& (slot.region != program.entry || slot.interface != Interface::Local)))
		{
			return Err(SemanticError::invalid(
				"invalid owned quantum slot or parameter",
			));
		}
		if slot.reference
			&& (slot.interface != Interface::Parameter
				|| !matches!(slot.ty, Type::Array { .. } | Type::Qubit(_)))
		{
			return Err(SemanticError::invalid("invalid reference interface"));
		}
		if matches!(slot.interface, Interface::Input | Interface::Output)
			&& (slot.region != program.entry || matches!(slot.ty, Type::Qubit(_)))
		{
			return Err(SemanticError::invalid("invalid program I/O interface"));
		}
		if slot.interface == Interface::Input && slot.mutable {
			return Err(SemanticError::invalid("input interface is immutable"));
		}
	}
	Ok(())
}
