//! Bind named inputs on the independently verified linear program.
#[cfg(test)]
mod tests;

use super::{CompileLimits, InputSpecialization, LanguageError, bindings, ssa, static_scalar};
use quest_language::{
	ssa::{Check, Instruction, InstructionKind as K, VerifiedProgram},
	vm::{ClassicalValue, RunInputs},
};
use std::collections::{BTreeMap, BTreeSet};

fn emit<R, M>(
	value: &ClassicalValue,
	ty: &ssa::Type,
	allocator: &mut ssa::ValueAllocator,
	span: Option<quest_language::SourceSpan>,
) -> Result<(ssa::ValueId, Vec<Instruction<R, M>>), LanguageError> {
	let mut emitted = Vec::new();
	let kind = match value {
		ClassicalValue::Scalar(v) => K::Constant(*v),
		ClassicalValue::Array(values) => {
			let element = ty
				.indexed()
				.ok_or(LanguageError::Unsupported("immutable input shape"))?;
			let mut items = Vec::with_capacity(values.len());
			for v in values {
				let (id, nested) = emit(v, &element, allocator, span)?;
				emitted.extend(nested);
				items.push(id);
			}
			K::Array { values: items }
		}
	};
	let result = allocator.allocate(ty.clone())?;
	let id = result.id;
	emitted.push(Instruction {
		kind,
		results: vec![result],
		span,
		linear_operands: vec![],
		linear_results: vec![],
		order: None,
	});
	Ok((id, emitted))
}

// Keep index loads dynamic. Check::Reference also appears in the matching
// call's storage accesses, while Check::Power is not a selection.
fn deferred_indices<R, M>(blocks: &[ssa::Block<R, M>]) -> BTreeSet<ssa::ValueId> {
	let mut protected = BTreeSet::new();
	for item in blocks.iter().flat_map(|b| &b.instructions) {
		for access in item.kind.accesses() {
			protected.extend(access.place.indices);
		}
		match &item.kind {
			K::Index { index, .. } => {
				protected.insert(*index);
			}
			K::CheckedTake { checks } => {
				for check in checks {
					if let Check::Selection { indices, .. } = check {
						protected.extend(indices);
					}
				}
			}
			_ => {}
		}
	}
	crate::classical::indices::dependencies(blocks, protected)
}

pub(super) fn specialize_graph(
	program: VerifiedProgram,
	inputs: &RunInputs,
	complete: bool,
	retained_bytes: usize,
	limits: CompileLimits,
) -> Result<(VerifiedProgram, InputSpecialization), LanguageError> {
	let input = program.snapshot();
	let working = retained_bytes
		.checked_mul(2)
		.ok_or(LanguageError::Budget("immutable input storage"))?;
	let (bound, bindings, _) = bindings(
		program.program().entry,
		program.slots(),
		inputs,
		complete,
		working,
		limits,
	)?;
	let mut raw = program.into_unverified();
	let allocator = raw.value_allocator(limits)?;
	apply(
		raw.entry,
		&mut raw.slots,
		&mut raw.blocks,
		&bound,
		allocator,
	)?;
	let checked = raw.verify(limits)?;
	let output = checked.snapshot();
	Ok((
		checked,
		InputSpecialization {
			input,
			output,
			bindings,
		},
	))
}

impl crate::structured::source::Invocation {
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn specialize(
		&self,
		inputs: &RunInputs,
		complete: bool,
		limits: CompileLimits,
	) -> Result<(Self, InputSpecialization), LanguageError> {
		use crate::classical::{reserve, table_bytes, working_bytes};
		let limits = self.edit_limits(limits)?;
		self.transform(|owner| {
			let input = owner.snapshot();
			let table = owner.program();
			let working = working_bytes(owner)?;
			reserve(limits, working)?;
			let (bound, bindings, extra) =
				bindings(table.entry, &table.slots, inputs, complete, working, limits)?;
			let remaining = reserve(reserve(limits, table_bytes(owner)?)?, extra)?;
			let allocator = table.value_allocator(remaining)?;
			let mut raw = table.clone();
			apply(
				raw.entry,
				&mut raw.slots,
				&mut raw.blocks,
				&bound,
				allocator,
			)?;
			drop(bound);
			let checked = raw.verify_with_captures(owner.captures().clone(), remaining)?;
			let output = checked.snapshot();
			Ok((
				checked,
				InputSpecialization {
					input,
					output,
					bindings,
				},
			))
		})
	}
}

// The two publications share one edit of the entry's linear SSA.
fn apply<R: Copy + Eq, M>(
	entry: R,
	slots: &mut [ssa::Slot<R>],
	blocks: &mut [ssa::Block<R, M>],
	bound: &super::BoundInputs,
	mut allocator: ssa::ValueAllocator,
) -> Result<(), LanguageError> {
	let deferred = deferred_indices(blocks);
	let constants = blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.filter_map(|item| {
			if let K::Constant(value) = item.kind {
				Some((item.results.first()?.id, value))
			} else {
				None
			}
		})
		.collect::<BTreeMap<_, _>>();
	for slot in slots {
		if bound.contains_key(&slot.id) {
			slot.interface = ssa::Interface::Local;
		}
	}
	for block in blocks {
		// Only the entry owns run inputs. Its order is local to this CFG.
		if block.region != entry {
			continue;
		}
		let mut output = Vec::with_capacity(block.instructions.len());
		for mut item in std::mem::take(&mut block.instructions) {
			match &item.kind {
				K::Input { slot, memory } if let Some((ty, value)) = bound.get(slot) => {
					let (value, emitted) = emit(value, ty, &mut allocator, item.span)?;
					output.extend(emitted);
					// The initializing store inherits both memory and order.
					item.kind = K::Store {
						place: ssa::Place {
							slot: *slot,
							indices: vec![],
						},
						value,
						memory: *memory,
						initializing: true,
					};
				}
				K::Load { place, .. }
					if let Some(value) = static_scalar(place, bound, &constants)
						&& !item.results.iter().any(|v| deferred.contains(&v.id)) =>
				{
					item.kind = K::Constant(*value);
					item.order = None;
				}
				_ => {}
			}
			output.push(item);
		}
		block.instructions = output;
		crate::classical::order::reconnect(block)?;
	}
	Ok(())
}
