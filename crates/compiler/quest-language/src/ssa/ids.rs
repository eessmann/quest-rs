//! Program-owned SSA identifiers, snapshot handles, and oracle indices.
use crate::semantic::SemanticError;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PROGRAM: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProgramId(u64);
impl ProgramId {
	pub(crate) fn fresh() -> Result<Self, SemanticError> {
		NEXT_PROGRAM
			.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
				value.checked_add(1)
			})
			.map(Self)
			.map_err(|_| SemanticError::budget("program identity exhausted"))
	}
	#[must_use]
	pub const fn value(self) -> u64 {
		self.0
	}
}
macro_rules! identity {
    ($($(#[$constructor:meta])* $name:ident),*) => { $(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name { owner: ProgramId, index: usize }
        impl $name {
            $(#[$constructor])*
            pub(crate) const fn new(owner: ProgramId, index: usize) -> Self { Self { owner, index } }
            #[must_use] pub const fn owner(self) -> ProgramId { self.owner }
            #[must_use] pub const fn index(self) -> usize { self.index }
        }
    )* };
}
// Separate newtypes prevent mixing logical identifier categories.
identity!(
	SlotId,
	ValueId,
	BlockId,
	RegionId,
	#[cfg(test)]
	LinearId
);

/// Identity of one immutable verified publication; clones retain this identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SnapshotId(pub(super) ProgramId);

/// A block position tied to an immutable publication, rather than a mutable edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BlockHandle {
	pub(super) snapshot: SnapshotId,
	pub(super) block: BlockId,
}
impl BlockHandle {
	#[must_use]
	pub const fn snapshot(self) -> SnapshotId {
		self.snapshot
	}
	#[must_use]
	pub const fn id(self) -> BlockId {
		self.block
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OracleId(usize);
impl OracleId {
	#[must_use]
	pub const fn new(capture: usize) -> Self {
		Self(capture)
	}
	#[must_use]
	pub const fn index(&self) -> usize {
		self.0
	}
}
