//! Bind named inputs on the independently verified linear program.
#[cfg(test)]
mod tests;

use super::{CompileLimits, InputSpecialization, LanguageError, bindings, ssa, static_scalar};
use quest_language::{
	ssa::linear::{Check, Instruction, InstructionKind as K, VerifiedProgram},
	vm::{ClassicalValue, RunInputs},
};
use std::collections::{BTreeMap, BTreeSet};

fn emit(
	value: &ClassicalValue,
	ty: &ssa::Type,
	allocator: &mut ssa::ValueAllocator,
	span: Option<quest_language::SourceSpan>,
) -> Result<(ssa::ValueId, Vec<Instruction>), LanguageError> {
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
fn deferred_indices(program: &ssa::linear::Program) -> BTreeSet<ssa::ValueId> {
	let mut protected = BTreeSet::new();
	for item in program.blocks.iter().flat_map(|b| &b.instructions) {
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
	crate::classical::indices::dependencies(program, protected)
}

fn specialize_graph(
	program: VerifiedProgram,
	inputs: &RunInputs,
	complete: bool,
	retained_bytes: usize,
	limits: CompileLimits,
) -> Result<(VerifiedProgram, InputSpecialization), LanguageError> {
	let input = program.snapshot();
	let (bound, bindings) = bindings(
		program.slots(),
		inputs,
		complete,
		|| Ok(retained_bytes),
		limits,
	)?;
	let mut raw = program.into_unverified();
	let mut allocator = raw.value_allocator(limits)?;
	let deferred = deferred_indices(&raw);
	let constants = raw
		.blocks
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
	for slot in &mut raw.slots {
		if bound.contains_key(&slot.id) {
			slot.interface = ssa::Interface::Local;
		}
	}
	for block in &mut raw.blocks {
		// Inputs belong only to the entry region. There can be no call
		// to this region whose order status needs updating.
		if block.region != raw.entry {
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
					if let Some(value) = static_scalar(place, &bound, &constants)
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
