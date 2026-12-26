//! Check the calling convention against the destination signature.
use super::{
	Block, Context, ErrorKind, Instruction, K, SemanticError, Type, modifiers_check, place_type,
	slot,
};
use crate::ssa::{Place, ValueId, linear::CallArgument};

pub(super) fn verify(
	context: &Context<'_>,
	block: &Block,
	item: &Instruction,
) -> Result<(), SemanticError> {
	let K::Call {
		region,
		arguments,
		modifiers,
		memory,
	} = &item.kind
	else {
		return Err(SemanticError::invalid("missing call"));
	};
	let program = context.program;
	let callee = program
		.regions
		.get(region.index())
		.filter(|r| r.id == *region && r.id != program.entry)
		.ok_or_else(|| SemanticError::invalid("invalid call destination"))?;
	if arguments.len() != callee.parameters.len() {
		return Err(SemanticError::invalid("call arity mismatch"));
	}
	if !callee.gate
		&& (!modifiers.is_empty()
			|| program
				.regions
				.get(block.region.index())
				.is_some_and(|r| r.gate))
	{
		return Err(SemanticError::new(
			ErrorKind::Type,
			"mixed subroutine with gate modifiers or in a gate",
		));
	}
	let mut operands = modifiers_check(context, modifiers)?;
	let mut references = Vec::new();
	for (argument, id) in arguments.iter().zip(&callee.parameters) {
		let parameter = program
			.slots
			.get(id.index())
			.ok_or_else(|| SemanticError::invalid("missing call parameter"))?;
		match argument {
			CallArgument::Value(id)
				if !parameter.reference && context.ty(*id)? == &parameter.ty => {}
			CallArgument::Quantum
				if parameter.reference && matches!(parameter.ty, Type::Qubit(_)) =>
			{
				operands = operands
					.checked_add(1)
					.ok_or_else(|| SemanticError::budget("call operand count overflow"))?;
			}
			CallArgument::Reference { place, mutable }
				if parameter.reference
					&& parameter.mutable == *mutable
					&& place_type(context, block, place)? == parameter.ty =>
			{
				let actual = slot(context, block, place.slot)?;
				if *mutable && !actual.mutable {
					return Err(SemanticError::new(
						ErrorKind::Alias,
						"mutable reference to immutable storage",
					));
				}
				references.push((place, *mutable));
			}
			_ => {
				return Err(SemanticError::invalid(
					"call argument convention or type mismatch",
				));
			}
		}
	}
	if operands != item.linear_operands.len() {
		return Err(SemanticError::invalid(
			"quantum argument or control arity mismatch",
		));
	}
	if memory.is_some() == references.is_empty() {
		return Err(SemanticError::invalid("invalid reference call memory"));
	}
	let result = (callee.result != Type::Void).then_some(&callee.result);
	if item
		.results
		.iter()
		.map(|value| &value.ty)
		.ne(result.into_iter().chain(memory.map(|_| &Type::Memory)))
	{
		return Err(SemanticError::invalid("call result type or count mismatch"));
	}
	disjoint(context, references)
}

// Normalize constant indices, including negative indices. Unknown indices
// only prove overlap when they are the very same SSA value. Other aliases
// still receive the run-time check.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Index {
	Known(usize),
	Dynamic(ValueId),
}

fn disjoint(context: &Context<'_>, references: Vec<(&Place, bool)>) -> Result<(), SemanticError> {
	if references.len() < 2 {
		return Ok(());
	}
	let mut paths = Vec::with_capacity(references.len());
	for (place, mutable) in references {
		let Some(Type::Array { dimensions, .. }) = context
			.program
			.slots
			.get(place.slot.index())
			.map(|slot| &slot.ty)
		else {
			return Err(SemanticError::invalid("array reference expected"));
		};
		let path = place
			.indices
			.iter()
			.zip(dimensions)
			.map(|(id, width)| {
				context
					.constants
					.get(id)
					.and_then(|value| value.to_index(*width).ok())
					.map_or(Index::Dynamic(*id), Index::Known)
			})
			.collect::<Vec<_>>();
		paths.push((place.slot, path, mutable));
	}
	paths.sort_unstable();
	// Prefixes precede all their descendants. Among active immutable
	// prefixes we only need the shortest. A mutable prefix conflicts with
	// its very first descendant.
	let mut prefix: Option<&(_, Vec<Index>, bool)> = None;
	for current in &paths {
		if let Some(previous) = prefix
			&& previous.0 == current.0
			&& current.1.starts_with(&previous.1)
		{
			if previous.2 || current.2 {
				return Err(SemanticError::new(
					ErrorKind::Alias,
					"overlapping mutable call references",
				));
			}
		} else {
			prefix = Some(current);
		}
	}
	Ok(())
}
