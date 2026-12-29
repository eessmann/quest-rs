//! Check the calling convention against the destination signature.
use super::{
	Block, Context, ErrorKind, Instruction, K, Owner, SemanticError, Signature, Type,
	modifiers_check, place_type, slot,
};
use crate::ssa::{CallArgument, Place, Repetition, ValueId, verify::tables::Modifiers};

// Collect the count alongside the other facts about each definition.
// The signature check below independently requires one value before
// the optional memory result for each non-void call.
pub(in crate::ssa::verify) fn last_invocation<R: Owner>(
	item: &Instruction<R>,
) -> Result<Option<(ValueId, std::num::NonZeroUsize)>, SemanticError> {
	if let K::Call { modifiers, .. } = &item.kind
		&& let Modifiers::Call(call) = R::modifiers(modifiers)
		&& let Some(value) = item.results.first()
		&& value.ty != Type::Memory
	{
		let Repetition::Fixed(repeat) = call.repeat else {
			return Err(SemanticError::invalid(
				"a procedure result requires a fixed positive count",
			)
			.at(item.span));
		};
		let count = std::num::NonZeroUsize::new(repeat.get()).ok_or_else(|| {
			SemanticError::invalid("a procedure result requires at least one invocation")
				.at(item.span)
		})?;
		return Ok(Some((value.id, count)));
	}
	Ok(None)
}

pub(super) fn verify<R: Owner>(
	context: &Context<'_, R>,
	caller: &Signature<'_, R>,
	block: &Block<R>,
	item: &Instruction<R>,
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
	let program = &context.program;
	let destination = program
		.get(*region)
		.filter(|r| Some(r.id) != context.root.main())
		.ok_or_else(|| SemanticError::invalid("invalid call destination"))?;
	if arguments.len() != destination.parameters.len() {
		return Err(SemanticError::invalid("call arity mismatch"));
	}
	let modifiers = R::modifiers(modifiers);
	let restricted = match modifiers {
		Modifiers::Gate(items) => !items.is_empty(),
		Modifiers::Call(call) => call.adjoint || !call.controls.is_empty(),
	};
	if !destination.body.allows_controls() && (restricted || caller.body.allows_controls()) {
		return Err(SemanticError::new(
			ErrorKind::Type,
			"mixed subroutine with gate modifiers or in a gate",
		));
	}
	let mut operands = match modifiers {
		Modifiers::Gate(items) => modifiers_check(context, items)?,
		Modifiers::Call(call) => {
			super::repetition(
				context,
				&call.repeat,
				matches!(
					destination.body,
					super::Body::Coherent(_, crate::ssa::RoutineKind::Unitary)
				),
			)?;
			call.controls.len()
		}
	};
	let mut references = Vec::new();
	for (argument, id) in arguments.iter().zip(destination.parameters) {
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
	// Reference checks can fail in the caller even if the callee itself is
	// total. Remaining order requirements come from the call graph.
	if matches!(modifiers, Modifiers::Call(_)) && !references.is_empty() && item.order.is_none() {
		return Err(SemanticError::invalid("missing reference call order token"));
	}
	let result = (*destination.result != Type::Void).then_some(destination.result);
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

fn disjoint<R: Owner>(
	context: &Context<'_, R>,
	references: Vec<(&Place, bool)>,
) -> Result<(), SemanticError> {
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
