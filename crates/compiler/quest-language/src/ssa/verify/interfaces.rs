//! Validate region signatures, captures, slot owners and unique initializers.
use super::{Body, Owner, Root, Tables};
use crate::{
	semantic::SemanticError,
	ssa::{InstructionKind as K, Interface, Type},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn verify<R: Owner>(context: &super::Context<'_, R>) -> Result<(), SemanticError> {
	let program = &context.program;
	let mut initializers = BTreeSet::new();
	let mut payloads = BTreeMap::new();
	let mut captures = BTreeMap::new();
	regions(context)?;
	slots(program, context.root)?;
	for block in program.blocks {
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
					if !matches!(context.root, Root::Main { block: entry, .. } if block.id == entry)
					{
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

fn regions<R: Owner>(context: &super::Context<'_, R>) -> Result<(), SemanticError> {
	let program = &context.program;
	// Definition collection has already checked each parameter owner.
	let mut oracles = BTreeMap::new();
	let mut parameters = program
		.slots
		.iter()
		.filter(|slot| slot.interface == Interface::Parameter)
		.map(|slot| slot.id)
		.collect::<BTreeSet<_>>();
	for (region, blocks) in program.signatures().zip(&context.blocks) {
		if let Body::Coherent(body, _) = region.body
			&& blocks.len() != usize::from(body.bindings.is_some())
		{
			return Err(SemanticError::invalid(
				"coherent routine owns unexpected control flow",
			));
		}
		let scalar_interface =
			region.body.allows_controls() || matches!(region.body, Body::Coherent(..));
		if scalar_interface
			&& region.parameters.iter().any(|id| {
				program
					.slots
					.get(id.index())
					.is_none_or(|slot| !matches!(slot.ty, Type::Qubit(1) | Type::Scalar(_)))
			}) {
			return Err(SemanticError::invalid("gate parameters must be scalar"));
		}
		if let Body::Region(legacy) = region.body {
			if legacy.terminal_fused && legacy.oracle.is_none() {
				return Err(SemanticError::invalid(
					"only a synthetic oracle can be target-fused",
				));
			}
			if let Some(oracle) = &legacy.oracle {
				let width = legacy.parameters.len();
				if oracles
					.insert(oracle.index(), width)
					.is_some_and(|prior| prior != width)
				{
					return Err(SemanticError::invalid("conflicting oracle widths"));
				}
				if !legacy.gate
					|| region.id == program.entry
					|| legacy.parameters.is_empty()
					|| blocks.len() != 1
					|| program
						.blocks
						.get(legacy.entry.index())
						.is_none_or(|block| !block.instructions.is_empty())
					|| legacy.parameters.iter().any(|id| {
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
		}
		if Some(region.id) == context.root.main()
			&& (region.body.allows_controls()
				|| !region.parameters.is_empty()
				|| *region.result != Type::Void)
		{
			return Err(SemanticError::invalid(
				"program entry must be a parameterless void mixed region",
			));
		}
		entry(program, &region.body)?;
		if *region.result != Type::Void {
			crate::semantic::storage_size(region.result)?;
		}
		if matches!(region.result, Type::Memory | Type::Qubit(_))
			|| (scalar_interface && *region.result != Type::Void)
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

fn entry<R: Owner>(program: &Tables<'_, R>, body: &Body<'_>) -> Result<(), SemanticError> {
	if let Some(id) = body.entry() {
		let entry = program
			.blocks
			.get(id.index())
			.ok_or_else(|| SemanticError::invalid("missing function entry"))?;
		if matches!(body, Body::Coherent(..))
			&& !matches!(
				entry.terminator,
				Some(crate::ssa::Terminator::Return { value: None, .. })
			) {
			return Err(SemanticError::invalid(
				"bindings must return directly to the caller",
			));
		}
		if !entry.predecessors.is_empty() || entry.arguments.len() != 1 {
			return Err(SemanticError::invalid(
				"function entry has invalid predecessors or arguments",
			));
		}
	}
	Ok(())
}

fn slots<R: Owner>(program: &Tables<'_, R>, root: Root<R>) -> Result<(), SemanticError> {
	let mut interface_names = BTreeSet::new();
	for slot in program.slots {
		if matches!(slot.interface, Interface::Input | Interface::Output)
			&& !interface_names.insert(&slot.name)
		{
			return Err(SemanticError::invalid("duplicate named program interface"));
		}
		if matches!(slot.ty, Type::Qubit(_))
			&& (!slot.mutable
				|| slot.ty == Type::Qubit(0)
				|| (!slot.reference
					&& (Some(slot.region) != root.main() || slot.interface != Interface::Local)))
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
			&& (Some(slot.region) != root.main() || matches!(slot.ty, Type::Qubit(_)))
		{
			return Err(SemanticError::invalid("invalid program I/O interface"));
		}
		if slot.interface == Interface::Input && slot.mutable {
			return Err(SemanticError::invalid("input interface is immutable"));
		}
	}
	Ok(())
}
