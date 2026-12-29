//! Account for the draft, promotion scratch and linear candidate together.
use super::{CompileLimits, Instruction, LinearId, LinearType, LinearValue, SemanticError, ssa};
use crate::semantic::draft;
use crate::{
	diagnostic::ResourceKind,
	semantic::retained::{Heap as _, sum},
};

pub(super) struct Values {
	owner: ssa::ProgramId,
	next: usize,
	limits: CompileLimits,
	pub(super) nodes: usize,
	bytes: usize,
}

fn check(kind: ResourceKind, used: usize, limit: usize) -> Result<(), SemanticError> {
	if used > limit {
		Err(SemanticError::limit(
			kind,
			used,
			limit,
			"linear promotion budget exceeded",
		))
	} else {
		Ok(())
	}
}

pub(super) fn bytes(count: usize, item: usize) -> Result<usize, SemanticError> {
	count
		.checked_mul(item)
		.ok_or_else(|| SemanticError::budget("linear promotion storage overflow"))
}

impl Values {
	pub(super) fn new(
		source: &draft::Program,
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		check(
			ResourceKind::CompileBlocks,
			source.blocks.len(),
			limits.blocks,
		)?;
		check(ResourceKind::CompileSlots, source.slots.len(), limits.slots)?;
		let mut qubits = 0;
		for slot in &source.slots {
			if let ssa::Type::Qubit(width) = slot.ty {
				qubits = sum([qubits, width])?;
			}
		}
		check(ResourceKind::Qubits, qubits, limits.qubits)?;
		let mut values = Self {
			owner: source.id,
			next: 0,
			limits,
			nodes: 0,
			bytes: 0,
		};
		// One draft plus space for converted arguments, checked reference
		// paths, and per-operand scratch. Classical values move unchanged.
		// Slot maps, caller lists and per-block vectors are width independent.
		values.charge(
			source.regions.len(),
			sum([
				size_of::<draft::Program>(),
				bytes(source.heap()?, 3)?,
				bytes(source.regions.len(), 512)?,
				bytes(source.slots.len(), 512)?,
				bytes(
					source.blocks.len(),
					const { size_of::<crate::ssa::Block>() + 4 * size_of::<Instruction>() },
				)?,
			])?,
		)?;
		for block in &source.blocks {
			values.charge(block.arguments.len(), 0)?;
		}
		Ok(values)
	}

	pub(super) fn charge(&mut self, nodes: usize, storage: usize) -> Result<(), SemanticError> {
		self.nodes = self
			.nodes
			.checked_add(nodes)
			.ok_or_else(|| SemanticError::budget("linear promotion node count overflow"))?;
		check(ResourceKind::CompileNodes, self.nodes, self.limits.nodes)?;
		self.bytes = sum([self.bytes, storage])?;
		check(
			ResourceKind::StorageBytes,
			self.bytes,
			self.limits.storage_bytes,
		)
	}

	pub(super) fn instructions(
		&mut self,
		count: usize,
		classical: usize,
	) -> Result<(), SemanticError> {
		// Include geometric vector growth. The initial small allocation
		// per block is already covered by the fixed allowance.
		self.charge(
			sum([count, classical])?,
			bytes(count, const { 2 * size_of::<Instruction>() })?,
		)
	}

	pub(super) fn define(&mut self, ty: LinearType) -> Result<LinearValue, SemanticError> {
		// Each definition has one use. Include capacity for both vectors,
		// the sparse element map and index lists on a static take.
		self.charge(
			1,
			const { 4 * (size_of::<LinearValue>() + size_of::<LinearId>()) + 128 },
		)?;
		let id = LinearId::new(self.owner, self.next);
		self.next = self
			.next
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("linear value identity overflow"))?;
		Ok(LinearValue { id, ty })
	}
}
