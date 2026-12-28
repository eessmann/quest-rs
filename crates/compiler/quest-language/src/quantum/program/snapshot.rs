//! Snapshot identifiers, program limits, dependency edges, and checked byte accumulation.
use super::super::{Error, OccurrenceId, Result};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PROGRAM: AtomicU64 = AtomicU64::new(1);
static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);
static NEXT_BOUND_SNAPSHOT: AtomicU64 = AtomicU64::new(1);
static NEXT_FUSED_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

pub fn fresh_program_owner() -> Result<u64> {
	NEXT_PROGRAM
		.try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
		.map_err(|_| Error::Budget("program identifiers"))
}

/// Mint an identity for a newly published immutable program snapshot.
/// # Errors
/// Rejects exhausted snapshot identifiers.
pub fn fresh_snapshot_id() -> Result<RegionSnapshotId> {
	let id = NEXT_SNAPSHOT
		.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
			value.checked_add(1)
		})
		.map_err(|_| Error::Budget("snapshot identifiers"))?;
	Ok(RegionSnapshotId(id))
}
/// Mint an identity for one new bound publication.
/// # Errors
/// Rejects exhausted bound snapshot identifiers.
pub fn fresh_bound_snapshot_id() -> Result<BoundSnapshotId> {
	let id = NEXT_BOUND_SNAPSHOT
		.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
			value.checked_add(1)
		})
		.map_err(|_| Error::Budget("bound snapshot identifiers"))?;
	Ok(BoundSnapshotId(id))
}
/// Mint an identity for one new terminal fused publication.
/// # Errors
/// Rejects exhausted fused snapshot identifiers.
pub fn fresh_fused_snapshot_id() -> Result<FusedSnapshotId> {
	let id = NEXT_FUSED_SNAPSHOT
		.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
			value.checked_add(1)
		})
		.map_err(|_| Error::Budget("fused snapshot identifiers"))?;
	Ok(FusedSnapshotId(id))
}

pub(super) fn add_retained(total: &mut usize, addition: usize) -> Result<()> {
	*total = total
		.checked_add(addition)
		.ok_or(Error::Budget("program storage"))?;
	Ok(())
}

#[derive(Debug, Clone, Copy)]
pub struct ProgramLimits {
	/// Cumulative work and storage for defining and calling retained routines.
	/// Binding gets a fresh budget shared by all the calls in the region.
	/// Width includes caller and handle controls. Depth counts verified frames,
	/// including inactive calls. Block and slot limits apply when constructing
	/// the SSA table, which is shared unchanged by finite calls.
	pub compile: crate::semantic::CompileLimits,
	pub max_qubits: usize,
	pub max_bits: usize,
	pub max_operations: usize,
	/// Maximum explicit or derived dependency edges retained in a region graph.
	pub max_dependencies: usize,
	/// Distinct live padded matrix payloads, including Gram scratch during channel admission.
	pub max_matrix_bytes: usize,
	/// Maximum retained rewrite-history storage.
	pub max_provenance_bytes: usize,
}
impl ProgramLimits {
	// Use the same metadata ceiling for ideal and compiled operations.
	// Matrix payloads and history have independent limits.
	pub(super) const fn fits_metadata(self, bytes: usize) -> bool {
		bytes.div_ceil(4096) <= self.max_operations
	}
}
impl Default for ProgramLimits {
	fn default() -> Self {
		Self {
			compile: crate::semantic::CompileLimits::default(),
			max_qubits: 1024,
			max_bits: 1 << 20,
			max_operations: 1 << 20,
			max_dependencies: 4 << 20,
			max_matrix_bytes: 64 * 1024 * 1024,
			max_provenance_bytes: 64 * 1024 * 1024,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DependencyKind {
	Quantum,
	Classical,
	Stochastic,
	Explicit,
}
/// A retained mandatory ordering edge and the reason it exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DependencyEdge {
	pub before: OccurrenceId,
	pub after: OccurrenceId,
	pub kind: DependencyKind,
}
/// Identity of the admitted ideal program from which a bound plan arose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RegionSnapshotId(u64);
impl RegionSnapshotId {
	/// A label inside historical evidence only. No region is issued here.
	#[cfg(feature = "templates")]
	pub(in crate::quantum) const fn historical(value: u64) -> Option<Self> {
		if value == 0 || value == u64::MAX {
			None
		} else {
			Some(Self(value))
		}
	}
	#[must_use]
	pub const fn value(self) -> u64 {
		self.0
	}
}
/// Identity of one immutable bound program publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BoundSnapshotId(u64);
impl BoundSnapshotId {
	#[must_use]
	pub const fn value(self) -> u64 {
		self.0
	}
}
/// Identity of one immutable terminal fused publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FusedSnapshotId(u64);
impl FusedSnapshotId {
	#[must_use]
	pub const fn value(self) -> u64 {
		self.0
	}
}
