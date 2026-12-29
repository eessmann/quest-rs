//! Reservations for execution and specialization. Definitions and slots are
//! unique across the acyclic call graph, so classical cells need only one table.
use super::super::{
	Address, Binding, ClassicalValue, Frame, QuantumControl, RuntimeCause, RuntimeContext,
	RuntimeValue,
	runtime::Span,
	storage::{output_storage_inner, type_bytes},
};
use super::{VerifiedProgram, registers::Wires};
use crate::classical::ScalarValue;
use crate::ssa::{Block, Check, InstructionKind as K, Type, Value};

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

pub(in crate::vm) const fn bytes<T>(count: usize) -> Option<usize> {
	count.checked_mul(size_of::<T>())
}

pub(in crate::vm) fn sum<const N: usize>(values: [usize; N]) -> Option<usize> {
	values.into_iter().try_fold(0usize, usize::checked_add)
}

fn definitions<R, M>(block: &Block<R, M>) -> impl Iterator<Item = &Value> + Clone {
	block
		.arguments
		.iter()
		.chain(block.instructions.iter().flat_map(|i| &i.results))
}

pub(in crate::vm) fn reserve<T, E>(count: usize) -> Result<Vec<T>, RuntimeCause<E>> {
	let mut values = Vec::new();
	values
		.try_reserve_exact(count)
		.map_err(|_| RuntimeCause::Allocation)?;
	Ok(values)
}

pub(super) fn classical_frame<E>(program: &VerifiedProgram) -> Result<Frame, RuntimeCause<E>> {
	let layout = ClassicalLayout::new(program.slots(), program.blocks())
		.ok_or(RuntimeCause::StorageLimit)?;
	cells(program.slots(), program.blocks(), &layout)
}

fn elements(ty: &Type) -> Option<usize> {
	match ty {
		Type::Array { dimensions, .. } => {
			dimensions.iter().copied().try_fold(1, usize::checked_mul)
		}
		_ => Some(0),
	}
}

#[derive(Default)]
pub(in crate::vm) struct ClassicalLayout {
	slots: usize,
	count: usize,
	sparse: usize,
	arguments: usize,
	elements: usize,
}

impl ClassicalLayout {
	pub fn new<R, M>(slots: &[crate::ssa::Slot<R>], blocks: &[Block<R, M>]) -> Option<Self> {
		let defs = blocks.iter().flat_map(definitions);
		let count = defs.clone().count();
		let sparse = if defs.clone().any(|v| v.id.index() >= count) {
			count
		} else {
			0
		};
		let cells = slots
			.iter()
			.map(|slot| &slot.ty)
			.chain(defs.map(|v| &v.ty))
			.try_fold(0usize, |n, ty| n.checked_add(elements(ty)?))?;
		let mut arguments = 1;
		let mut payload = 0;
		for block in blocks {
			arguments = arguments.max(block.arguments.len());
			payload = payload.max(
				block
					.arguments
					.iter()
					.try_fold(0usize, |n, v| n.checked_add(elements(&v.ty)?))?,
			);
		}
		Some(Self {
			slots: slots.len(),
			count,
			sparse,
			arguments,
			elements: cells.checked_add(payload)?,
		})
	}

	pub fn bytes(&self) -> Option<usize> {
		sum([
			bytes::<Binding>(self.slots)?,
			bytes::<RuntimeValue>(self.count.checked_add(self.arguments)?)?,
			bytes::<usize>(self.sparse)?,
			bytes::<ScalarValue>(self.elements)?,
		])
	}
}

pub(in crate::vm) fn cells<R, M, E>(
	slots: &[crate::ssa::Slot<R>],
	blocks: &[Block<R, M>],
	layout: &ClassicalLayout,
) -> Result<Frame, RuntimeCause<E>> {
	let defs = blocks.iter().flat_map(definitions);
	let count = layout.count;
	let mut sparse_ids = reserve(layout.sparse)?;
	if layout.sparse != 0 {
		sparse_ids.extend(defs.clone().map(|v| v.id.index()));
		sparse_ids.sort_unstable();
	}
	let mut start = 0usize;
	let mut vacant = |ty: &Type| {
		let len = elements(ty).ok_or(RuntimeCause::StorageLimit)?;
		let span = Span { start, len };
		start = start.checked_add(len).ok_or(RuntimeCause::StorageLimit)?;
		Ok::<_, RuntimeCause<E>>(RuntimeValue::Vacant(span))
	};
	let mut bindings = reserve(slots.len())?;
	for slot in slots {
		bindings.push(Binding::Owned(vacant(&slot.ty)?));
	}
	let mut values = reserve(count)?;
	values.resize(count, RuntimeValue::Memory);
	let mut frame = Frame {
		slots: bindings,
		values,
		sparse_ids,
		data: Vec::new(),
		edge_start: 0,
		pending: Vec::new(),
	};
	for value in defs {
		let index = frame.value_index(value.id)?;
		*frame
			.values
			.get_mut(index)
			.ok_or(RuntimeCause::InvalidVerifiedProgram("value index"))? = vacant(&value.ty)?;
	}
	frame.edge_start = start;
	frame.data = reserve(layout.elements)?;
	frame
		.data
		.resize(layout.elements, ScalarValue::boolean(false));
	frame.pending = reserve(layout.arguments)?;
	Ok(frame)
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
		// Identity, consumer, address list and bound power.
		bytes::<usize>(5)?,
		size_of::<Option<super::super::repetition::BoundPower>>(),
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
				size_of::<ClassicalValue>(),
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
		size_of::<Address>(),
		size_of::<ClassicalValue>(),
		bytes::<usize>(3)?,
		size_of::<Wires>(),
	])?;
	// The storage policy charges a full classical cell and payload per
	// definition, including its simultaneous edge copy. Flat slices fit
	// inside this allowance. Retain headroom for the largest three values,
	// reference paths, slot bookkeeping and diagnostic rollback.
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
