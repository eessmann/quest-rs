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
	/// True only for target-fused synthetic oracle regions inside a target publication.
	/// Portable verification and artifact loading reject `terminal_fused == true`.
	#[cfg_attr(feature = "serde", serde(default))]
	pub terminal_fused: bool,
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
	/// Rejects any region marked `terminal_fused`.
	///
	/// # Errors
	/// Rejects any malformed, target-fused, or unsupported executable representation.
	pub fn verify(self, limits: CompileLimits) -> Result<VerifiedProgram, SemanticError> {
		if self.regions.iter().any(|region| region.terminal_fused) {
			return Err(SemanticError::invalid(
				"target-fused regions cannot pass portable SSA verification",
			));
		}
		self.verify_inner(limits)
	}

	/// Independently verify a target-stage SSA program that may contain
	/// `terminal_fused` synthetic oracle regions. Never use for portable stages.
	///
	/// # Errors
	/// Rejects any malformed or unsupported executable representation.
	pub fn verify_target(self, limits: CompileLimits) -> Result<VerifiedProgram, SemanticError> {
		self.verify_inner(limits)
	}

	fn verify_inner(self, limits: CompileLimits) -> Result<VerifiedProgram, SemanticError> {
		let summary = verify::verify(&self, limits)?;
		Ok(VerifiedProgram {
			program: self,
			snapshot: SnapshotId(ProgramId::fresh()?),
			requirements: summary.requirements,
			reachable_payloads: summary.reachable_payloads,
			reachable_oracles: summary.reachable_oracles,
			reachable_reset: summary.reachable_reset,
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
	reachable_payloads: std::collections::BTreeSet<usize>,
	reachable_oracles: std::collections::BTreeSet<usize>,
	reachable_reset: bool,
}
impl VerifiedProgram {
	/// Backend requirements derived when this snapshot was verified.
	#[must_use]
	pub const fn requirements(&self) -> BackendRequirements {
		self.requirements
	}

	/// Capture IDs of `Payload` instructions reachable from the entry region.
	#[must_use]
	pub const fn reachable_payloads(&self) -> &std::collections::BTreeSet<usize> {
		&self.reachable_payloads
	}

	/// Capture IDs of `Oracle` regions reachable from the entry region.
	#[must_use]
	pub const fn reachable_oracles(&self) -> &std::collections::BTreeSet<usize> {
		&self.reachable_oracles
	}

	/// Whether any `Reset` instruction is reachable from the entry region.
	#[must_use]
	pub const fn reachable_reset(&self) -> bool {
		self.reachable_reset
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
