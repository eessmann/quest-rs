//! Program-local definitions for editing. No candidate is executable by construction.

pub(super) mod captures;
mod coherent;
mod retained;

pub use coherent::{
	CallModifiers, CoherentBody, CoherentInstruction, CoherentOperation, PhaseTerm, PowerFactor,
	RepeatCount, Repetition, RoutineAngle, RoutineBinding,
};

use super::{Block, BlockId, ProgramId, RoutineId, Slot, SlotId, Type, ValueAllocator};
use crate::{
	diagnostic::ResourceKind,
	semantic::{CompileLimits, SemanticError, retained::sum},
};

/// The claim to check against every operation and transitive call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineKind {
	Unitary,
	Numerical,
	Effectful,
}

/// A single definition. Its identity is its position within the owning program.
/// Parameters name slots in signature order, including classical references.
#[derive(Debug, Clone)]
pub struct Routine {
	pub id: RoutineId,
	pub name: String,
	pub parameters: Vec<SlotId>,
	pub result: Type,
	pub kind: RoutineKind,
	pub body: RoutineBody,
}

#[derive(Debug, Clone)]
pub enum RoutineBody {
	Coherent(CoherentBody),
	/// Entry into the program's linear SSA control flow graph.
	ControlFlow {
		entry: BlockId,
	},
}

/// Mutable, untrusted routine table and its shared slot and block namespaces.
/// Editing may temporarily leave forward references or an incomplete entry.
#[derive(Debug, Clone)]
pub struct RoutineProgram {
	pub id: ProgramId,
	// Finite programs and SSA must never mint the same symbolic parameter.
	pub(crate) angle_owner: u64,
	pub entry: RoutineId,
	/// A table without source blocks needs no mapping. In linked tables
	/// a synthetic block has no original source location.
	pub(crate) source: Vec<Option<super::bindings::BlockSource>>,
	pub routines: Vec<Routine>,
	pub blocks: Vec<Block<RoutineId, CallModifiers<Repetition>>>,
	pub slots: Vec<Slot<RoutineId>>,
}

impl RoutineProgram {
	/// Start an empty candidate whose entry will be the first routine.
	/// Reserve only the top-level tables. Callers supply nested contents and
	/// must admit those allocations separately before constructing them.
	///
	/// # Errors
	/// Rejects identity exhaustion, size overflow, exhausted limits or allocation failure.
	pub fn with_capacity(
		routines: usize,
		blocks: usize,
		slots: usize,
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		let size = sum([
			size_of::<Self>(),
			bytes::<Routine>(routines)?,
			bytes::<Block<RoutineId, CallModifiers<Repetition>>>(blocks)?,
			bytes::<Slot<RoutineId>>(slots)?,
		])?;
		for (resource, demand, limit) in [
			(ResourceKind::CompileNodes, routines, limits.nodes),
			(ResourceKind::CompileBlocks, blocks, limits.blocks),
			(ResourceKind::CompileSlots, slots, limits.slots),
			(ResourceKind::StorageBytes, size, limits.storage_bytes),
		] {
			if demand > limit {
				return Err(SemanticError::limit(
					resource,
					demand,
					limit,
					"routine table capacity",
				));
			}
		}
		let id = ProgramId::fresh()?;
		Ok(Self {
			id,
			angle_owner: crate::quantum::program::fresh_program_owner()
				.map_err(|_| SemanticError::budget("routine angle identity exhausted"))?,
			entry: RoutineId::new(id, 0),
			source: Vec::new(),
			routines: reserve(routines)?,
			blocks: reserve(blocks)?,
			slots: reserve(slots)?,
		})
	}

	/// Name a definition, including a forward reference in this candidate.
	#[must_use]
	pub const fn routine_id(&self, index: usize) -> RoutineId {
		RoutineId::new(self.id, index)
	}

	/// Name a slot, including a forward reference in this candidate.
	#[must_use]
	pub const fn slot_id(&self, index: usize) -> SlotId {
		SlotId::new(self.id, index)
	}

	/// The symbolic identity for a formal slot, including forward references.
	/// The slot index is program-wide. Even cancelled parameter leaves must
	/// belong to the containing routine's scalar parameters at verification.
	/// # Errors
	/// Rejects a slot from another candidate.
	pub fn angle_parameter(&self, slot: SlotId) -> Result<crate::ParameterId, SemanticError> {
		if slot.owner() != self.id {
			return Err(SemanticError::invalid("foreign angle parameter slot"));
		}
		Ok(crate::ParameterId {
			owner: self.angle_owner,
			index: slot.index(),
		})
	}

	/// Name a block, including a forward reference in this candidate.
	#[must_use]
	pub const fn block_id(&self, index: usize) -> BlockId {
		BlockId::new(self.id, index)
	}

	/// Allocate fresh values for one edit. Existing definitions, including
	/// order tokens, count against the same allowance as new ones.
	/// # Errors
	/// Rejects exhausted value or identity budgets. Does not verify the graph.
	pub fn value_allocator(&self, limits: CompileLimits) -> Result<ValueAllocator, SemanticError> {
		let classical = self.blocks.iter().flat_map(|block| {
			block
				.arguments
				.iter()
				.chain(block.instructions.iter().flat_map(|op| &op.results))
		});
		let linear = self.blocks.iter().flat_map(|block| {
			block.linear_arguments.iter().map(|value| value.id).chain(
				block
					.instructions
					.iter()
					.flat_map(super::Instruction::linear_definitions),
			)
		});
		let coherent = self
			.routines
			.iter()
			.filter_map(|routine| match &routine.body {
				RoutineBody::Coherent(body) => Some(body),
				RoutineBody::ControlFlow { .. } => None,
			})
			.flat_map(|body| {
				body.linear_arguments
					.iter()
					.chain(body.instructions.iter().flat_map(|op| &op.linear_results))
			})
			.map(|value| value.id);
		ValueAllocator::new(
			self.id,
			classical.map(|value| value.id),
			linear.chain(coherent),
			limits,
		)
	}

	/// Resolve an existing entry only in the program that allocated its ID.
	#[must_use]
	pub fn routine(&self, id: RoutineId) -> Option<&Routine> {
		self.routines
			.get(id.index())
			.filter(|row| id.owner() == self.id && row.id == id)
	}
}

fn bytes<T>(count: usize) -> Result<usize, SemanticError> {
	count
		.checked_mul(size_of::<T>())
		.ok_or_else(|| SemanticError::budget("routine table size overflow"))
}

fn reserve<T>(count: usize) -> Result<Vec<T>, SemanticError> {
	let mut table = Vec::new();
	table
		.try_reserve_exact(count)
		.map_err(|_| SemanticError::budget("routine table allocation"))?;
	Ok(table)
}
