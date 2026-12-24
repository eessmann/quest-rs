//! SSA regions, unverified candidate programs, backend requirements, and verified snapshots.
use super::{
	Block, BlockHandle, BlockId, OracleId, ProgramId, RegionId, Slot, SlotId, SnapshotId, Type,
	verify,
};
use crate::semantic::{CompileLimits, SemanticError};

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Region {
	pub id: RegionId,
	pub name: String,
	pub entry: BlockId,
	pub parameters: Vec<SlotId>,
	pub result: Type,
	pub gate: bool,
	pub oracle: Option<OracleId>,
}
/// Mutable candidate representation. No executor should accept it directly.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Program {
	pub id: ProgramId,
	pub entry: RegionId,
	pub regions: Vec<Region>,
	pub blocks: Vec<Block>,
	pub slots: Vec<Slot>,
}
impl Program {
	pub(crate) fn validate(&self, limits: CompileLimits) -> Result<(), SemanticError> {
		verify::verify(self, limits).map(|_| ())
	}

	/// Independently verify ownership, CFG, dominance, types, memory effects and resources.
	///
	/// # Errors
	/// Rejects any malformed or unsupported executable representation.
	pub fn verify(self, limits: CompileLimits) -> Result<VerifiedProgram, SemanticError> {
		let requirements = verify::verify(&self, limits)?;
		Ok(VerifiedProgram {
			program: self,
			snapshot: SnapshotId(ProgramId::fresh()?),
			requirements,
		})
	}
}

/// Optional backend operations used by the entry region or its transitive callees.
/// Both arms of a branch contribute regardless of the inputs to a particular run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendRequirements {
	pub(in crate::ssa) payload: bool,
	pub(in crate::ssa) oracle: bool,
}
impl BackendRequirements {
	#[must_use]
	pub const fn payload(self) -> bool {
		self.payload
	}
	#[must_use]
	pub const fn oracle(self) -> bool {
		self.oracle
	}
}

/// A program whose executable invariants passed independent verification.
///
/// ```compile_fail
/// use quest_language::ssa::{Program, VerifiedProgram};
/// fn forge(program: Program) -> VerifiedProgram { VerifiedProgram { program } }
/// ```
///
/// ```compile_fail
/// use quest_language::ssa::{ValueId, SlotId};
/// fn confuse(value: ValueId) -> SlotId { value }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedProgram {
	program: Program,
	snapshot: SnapshotId,
	requirements: BackendRequirements,
}
impl VerifiedProgram {
	/// Backend requirements derived when this snapshot was verified.
	#[must_use]
	pub const fn requirements(&self) -> BackendRequirements {
		self.requirements
	}

	#[must_use]
	pub const fn snapshot(&self) -> SnapshotId {
		self.snapshot
	}

	/// Attach the current publication identity after checking the block owner.
	#[must_use]
	pub fn block_handle(&self, block: BlockId) -> Option<BlockHandle> {
		self.program
			.blocks
			.get(block.index())
			.filter(|value| value.id == block)
			.map(|_| BlockHandle {
				snapshot: self.snapshot,
				block,
			})
	}

	/// Resolve a handle only in the publication from which it was obtained.
	#[must_use]
	pub fn block(&self, handle: BlockHandle) -> Option<&Block> {
		if handle.snapshot != self.snapshot {
			return None;
		}
		self.program
			.blocks
			.get(handle.block.index())
			.filter(|block| block.id == handle.block)
	}
	/// Owned bytes including nested allocation capacities; excludes allocator bookkeeping.
	///
	/// # Errors
	/// Returns a resource error if byte accounting overflows.
	pub fn retained_bytes(&self) -> Result<usize, SemanticError> {
		use crate::semantic::retained::Heap as _;
		crate::semantic::retained::sum([std::mem::size_of::<Self>(), self.program.heap()?])
	}

	#[must_use]
	pub fn blocks(&self) -> &[Block] {
		&self.program.blocks
	}
	#[must_use]
	pub fn slots(&self) -> &[Slot] {
		&self.program.slots
	}
	#[must_use]
	pub fn regions(&self) -> &[Region] {
		&self.program.regions
	}
	#[must_use]
	pub const fn program(&self) -> &Program {
		&self.program
	}
	#[must_use]
	pub fn into_unverified(self) -> Program {
		self.program
	}
}
