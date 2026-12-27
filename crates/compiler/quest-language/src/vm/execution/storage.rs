//! Reservations for execution and specialization. Definitions and slots are
//! unique across the acyclic call graph, so classical cells need only one table.
use super::super::{
	Address, Binding, Frame, QuantumControl, RuntimeContext, RuntimeValue,
	storage::{output_storage_inner, type_bytes},
};
use super::{VerifiedProgram, registers::Wires};
use crate::ssa::{Block, Check, InstructionKind as K, Type, Value};
use std::cell::RefCell;

fn payload(ty: &Type) -> Option<usize> {
	match ty {
		Type::Qubit(_) => Some(0),
		_ => type_bytes(ty),
	}
}

/// Owned outputs, including map nodes, names and nested arrays.
#[must_use]
pub fn output_storage(program: &VerifiedProgram) -> Option<usize> {
	output_storage_inner(program.slots())
}

const fn bytes<T>(count: usize) -> Option<usize> {
	count.checked_mul(size_of::<T>())
}

fn sum<const N: usize>(values: [usize; N]) -> Option<usize> {
	values.into_iter().try_fold(0usize, usize::checked_add)
}

fn definitions<R, M>(block: &Block<R, M>) -> impl Iterator<Item = &Value> + Clone {
	block
		.arguments
		.iter()
		.chain(block.instructions.iter().flat_map(|i| &i.results))
}

pub(super) fn classical_frame(program: &VerifiedProgram) -> Frame {
	cells(program.slots().len(), program.blocks())
}

pub(in crate::vm) fn cells<R, M>(slots: usize, blocks: &[Block<R, M>]) -> Frame {
	let defs = blocks.iter().flat_map(definitions);
	let count = defs.clone().count();
	let mut sparse_ids = Vec::new();
	if defs.clone().any(|v| v.id.index() >= count) {
		sparse_ids.reserve_exact(count);
		sparse_ids.extend(defs.map(|v| v.id.index()));
		sparse_ids.sort_unstable();
	}
	Frame {
		slots: vec![None; slots],
		values: vec![None; count],
		sparse_ids,
	}
}

/// Conservative simultaneous scratch for the selected frame limit. Gate
/// buffers grow against the remaining allowance as requests are emitted.
#[must_use]
pub fn runtime_storage(program: &VerifiedProgram, call_frames: usize) -> Option<usize> {
	cfg_bytes(
		program.slots(),
		program.blocks(),
		call_frames.min(program.regions().len()),
	)
}

// Multiple groups can be held in the same block. Each address may
// include a reference path inherited from an outer procedure.
fn selection_bytes(group: &[Check], paths: usize) -> Option<usize> {
	let count = group
		.iter()
		.filter(|check| matches!(check, Check::Reference(_)))
		.count();
	sum([
		size_of::<super::registers::Selection>(),
		bytes::<Address>(count)?,
		bytes::<usize>(count.checked_mul(paths)?)?,
	])
}

pub(in crate::vm) fn cfg_bytes<R, M>(
	frame_slots: &[crate::ssa::Slot<R>],
	blocks: &[Block<R, M>],
	frames: usize,
) -> Option<usize> {
	let mut wires = 0usize;
	let mut slots = 0usize;
	let mut largest = 0usize;
	let mut paths = 0usize;
	let mut references = 0usize;
	for slot in frame_slots {
		if let Type::Qubit(width) = slot.ty
			&& !slot.reference
		{
			wires = wires.checked_add(width)?;
		}
		let data = payload(&slot.ty)?;
		slots = slots.checked_add(data)?;
		largest = largest.max(data);
		if let Type::Array { dimensions, .. } = &slot.ty {
			references = references.checked_add(usize::from(slot.reference))?;
			paths = paths.max(dimensions.len());
		}
	}
	let mut values = 0usize;
	let mut max_block = 0usize;
	let mut all_blocks = 0usize;
	let mut scratch = 0usize;
	for block in blocks {
		let mut count = block.linear_arguments.len();
		let mut held = 0usize;
		for item in &block.instructions {
			count = sum([
				count,
				item.linear_results.len(),
				usize::from(item.order.is_some()),
			])?;
			let operands = item.linear_operands.len();
			let extra = match &item.kind {
				K::Barrier { all: false } => bytes::<usize>(wires)?,
				K::CheckedTake { checks: group } => {
					held = held.checked_add(selection_bytes(group, paths)?)?;
					bytes::<(crate::ssa::LinearId, Wires)>(item.linear_results.len())?
				}
				K::Call { arguments, .. } => {
					bytes::<Wires>(operands)?.checked_add(bytes::<f64>(arguments.len())?)?
				}
				K::Assert { message, .. } => message.len(),
				K::Load { place, .. } | K::Store { place, .. } => {
					bytes::<usize>(place.indices.len())?
				}
				K::Builtin { arguments, .. } => {
					bytes::<crate::classical::ScalarValue>(arguments.len())?
				}
				_ => 0,
			};
			scratch = scratch.max(sum([
				extra,
				bytes::<Wires>(operands)?,
				bytes::<QuantumControl>(operands)?,
				bytes::<usize>(operands)?,
			])?);
		}
		for value in definitions(block) {
			let data = payload(&value.ty)?;
			values = sum([
				values,
				size_of::<Option<RuntimeValue>>(),
				size_of::<usize>(),
				data,
			])?;
			largest = largest.max(data);
		}
		let block_storage = sum([
			bytes::<Wires>(count)?,
			bytes::<usize>(count)?,
			held,
			bytes::<Wires>(block.linear_outputs.len())?,
		])?;
		max_block = max_block.max(block_storage);
		all_blocks = all_blocks.checked_add(block_storage)?;
	}
	let cells = sum([
		size_of::<Option<Binding>>(),
		size_of::<RefCell<Option<RuntimeValue>>>(),
		bytes::<usize>(2)?,
		size_of::<Wires>(),
	])?;
	// The chosen edge and replacements of existing classical values can
	// temporarily own a second copy. Address reads also clone their root.
	let frame = sum([
		bytes::<RuntimeContext>(2)?,
		scratch,
		bytes::<usize>(paths.checked_mul(4)?)?,
		512,
	])?;
	sum([
		output_storage_inner(frame_slots)?,
		slots,
		frame_slots.len().checked_mul(cells)?,
		bytes::<usize>(paths.checked_mul(references)?)?,
		values.checked_mul(2)?,
		largest.checked_mul(3)?,
		all_blocks.min(max_block.checked_mul(frames)?),
		frame.checked_mul(frames)?,
	])
}
