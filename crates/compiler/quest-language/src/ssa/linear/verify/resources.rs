//! Bound every candidate-dependent allocation before building any tables.
use super::{CompileLimits, Program, SemanticError};
use crate::{
	diagnostic::ResourceKind,
	semantic::{
		retained::{Heap as _, sum},
		storage_size,
	},
	ssa::{
		Type,
		linear::{InstructionKind as K, VerifiedProgram},
	},
};

fn charge(kind: ResourceKind, requested: usize, limit: usize) -> Result<(), SemanticError> {
	if requested > limit {
		return Err(SemanticError::limit(
			kind,
			requested,
			limit,
			"linear SSA verification budget exceeded",
		));
	}
	Ok(())
}

fn bytes(count: usize, size: usize) -> Result<usize, SemanticError> {
	count
		.checked_mul(size)
		.ok_or_else(|| SemanticError::budget("verification working storage overflow"))
}

pub(super) fn admit(program: &Program, limits: CompileLimits) -> Result<usize, SemanticError> {
	let blocks = program.blocks.len();
	charge(ResourceKind::CompileBlocks, blocks, limits.blocks)?;
	charge(
		ResourceKind::CompileSlots,
		program.slots.len(),
		limits.slots,
	)?;
	let mut storage = 0;
	let mut qubits = 0;
	let mut classical = 0;
	let mut rank = 1;
	for slot in &program.slots {
		storage = sum([storage, storage_size(&slot.ty)?])?;
		if let Type::Qubit(width) = slot.ty {
			qubits = sum([qubits, width])?;
		} else {
			classical = sum([classical, 1])?;
			if let Type::Array { dimensions, .. } = &slot.ty {
				rank = rank.max(dimensions.len());
			}
		}
	}
	charge(ResourceKind::Qubits, qubits, limits.qubits)?;
	let mut partial = 0;
	let mut nodes = program.regions.len();
	let mut linear = 0;
	for block in &program.blocks {
		nodes = sum([nodes, block.arguments.len(), block.instructions.len()])?;
		linear = sum([linear, block.linear_arguments.len()])?;
		for item in &block.instructions {
			nodes = sum([nodes, item.results.len()])?;
			// Repeating a single input in successive array literals can
			// multiply the payload while the candidate itself stays small.
			for result in &item.results {
				if matches!(result.ty, Type::Array { .. }) {
					storage = sum([storage, storage_size(&result.ty)?])?;
				}
			}
			linear = sum([
				linear,
				item.linear_results.len(),
				usize::from(item.order.is_some()),
			])?;
			if matches!(&item.kind, K::Store { place, .. } if !place.indices.is_empty()) {
				partial = sum([partial, 1])?;
			}
		}
	}
	charge(
		ResourceKind::CompileNodes,
		sum([nodes, linear])?,
		limits.nodes,
	)?;

	// Allow for nested operand scratch and type copies, definition tables,
	// call graph, capture sets, two successors per block, and simultaneous
	// incoming/outgoing assignment facts including partial writes. Neither
	// the largest ID nor the declared width determines a table length.
	let retained = sum([size_of::<VerifiedProgram>(), program.heap()?])?;
	let paths = bytes(partial, sum([128, bytes(rank, size_of::<usize>())?])?)?;
	let assignment = sum([bytes(classical, 512)?, bytes(paths, 4)?])?;
	let working = sum([
		storage,
		bytes(retained, 4)?,
		bytes(nodes, 256)?,
		bytes(linear, 256)?,
		bytes(blocks, sum([1536, assignment])?)?,
	])?;
	charge(ResourceKind::StorageBytes, working, limits.storage_bytes)?;
	Ok(linear)
}
