//! Resource, node, qubit, and verifier working-storage admission checks.
use super::{Program, Type, node_count};
use crate::semantic::draft;
use crate::{
	diagnostic::ResourceKind,
	semantic::{CompileLimits, SemanticError, retained::Heap as _, storage_size},
};

pub(super) fn verify(program: &Program, limits: CompileLimits) -> Result<(), SemanticError> {
	if program.blocks.len() > limits.blocks {
		return Err(SemanticError::limit(
			ResourceKind::CompileBlocks,
			program.blocks.len(),
			limits.blocks,
			"block budget exceeded",
		));
	}
	if program.slots.len() > limits.slots {
		return Err(SemanticError::limit(
			ResourceKind::CompileSlots,
			program.slots.len(),
			limits.slots,
			"slot budget exceeded",
		));
	}
	let nodes = node_count(program)?;
	let retained =
		crate::semantic::retained::sum([std::mem::size_of::<Program>(), program.heap()?])?;
	let mut storage = 0usize;
	let mut qubits = 0usize;
	for slot in &program.slots {
		storage = storage
			.checked_add(storage_size(&slot.ty)?)
			.ok_or_else(|| SemanticError::budget("storage overflow"))?;
		if let Type::Qubit(count) = slot.ty {
			qubits = qubits
				.checked_add(count)
				.ok_or_else(|| SemanticError::budget("qubit count overflow"))?;
		}
	}
	let analysis = analysis_storage(program, nodes, storage, retained)?;
	if analysis > limits.storage_bytes {
		return Err(SemanticError::limit(
			ResourceKind::StorageBytes,
			analysis,
			limits.storage_bytes,
			"verification working storage budget exceeded",
		));
	}
	if nodes > limits.nodes {
		return Err(SemanticError::limit(
			ResourceKind::CompileNodes,
			nodes,
			limits.nodes,
			"IR node budget exceeded",
		));
	}
	if storage > limits.storage_bytes {
		return Err(SemanticError::limit(
			ResourceKind::StorageBytes,
			storage,
			limits.storage_bytes,
			"storage budget exceeded",
		));
	}
	if qubits > limits.qubits {
		return Err(SemanticError::limit(
			ResourceKind::Qubits,
			qubits,
			limits.qubits,
			"qubit budget exceeded",
		));
	}

	Ok(())
}
fn analysis_storage(
	program: &Program,
	nodes: usize,
	storage: usize,
	retained: usize,
) -> Result<usize, SemanticError> {
	let edge_count = program
		.blocks
		.iter()
		.try_fold(0usize, |count, block| {
			count.checked_add(block.predecessors.len())
		})
		.ok_or_else(|| SemanticError::budget("verification edge count overflow"))?;
	// Dominators retain a graph and immediate-parent tree, not a set per pair
	// of blocks. Definite assignment still keeps block-by-slot facts.
	program
		.blocks
		.len()
		.checked_add(edge_count)
		.and_then(|graph| {
			program
				.blocks
				.len()
				.checked_mul(program.slots.len())
				.and_then(|slots| graph.checked_add(slots))
		})
		.and_then(|entries| entries.checked_mul(512))
		.and_then(|bytes| {
			nodes
				.checked_mul(256)
				.and_then(|values| bytes.checked_add(values))
		})
		.and_then(|bytes| bytes.checked_add(storage))
		.and_then(|bytes| {
			retained
				.checked_mul(4)
				.and_then(|retained| bytes.checked_add(retained))
		})
		.and_then(|bytes| {
			partial_working_set(program).and_then(|partial| bytes.checked_add(partial))
		})
		.ok_or_else(|| SemanticError::budget("verification storage overflow"))
}
fn partial_working_set(program: &Program) -> Option<usize> {
	let writes = program.blocks.iter().flat_map(|block| &block.instructions).filter(|item| matches!(&item.kind, draft::InstructionKind::Store { place, .. } if !place.indices.is_empty())).count();
	let rank = program
		.slots
		.iter()
		.filter_map(|slot| match &slot.ty {
			Type::Array { dimensions, .. } => Some(dimensions.len()),
			_ => None,
		})
		.max()
		.unwrap_or(1);
	rank.checked_mul(std::mem::size_of::<usize>())
		.and_then(|bytes| bytes.checked_add(128))
		.and_then(|bytes| bytes.checked_mul(writes))
		.and_then(|bytes| bytes.checked_mul(program.blocks.len()))
		.and_then(|bytes| bytes.checked_mul(4))
}
