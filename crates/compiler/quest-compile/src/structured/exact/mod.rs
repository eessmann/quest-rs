//! Guarded exact quantum transformations within independently verified SSA blocks.
//! CFG edges never enter a quantum dependency window. Floating constants grant
//! structural inverse equality only; they never become ideal rational-pi angles.
//!
//! Scalar statically indexed storage is identified by its resolved slot and
//! normalized index. Reference parameters, broadcasts, dynamic indices, powers,
//! unsupported effects and calls stop a window. Only nontrapping SSA constants
//! may be hoisted before a replacement; potentially trapping classical work is
//! retained as a boundary. Guarded cancellation can cross only disjoint gates or
//! known diagonal gates. Clifford+T affine windows additionally use exact phase
//! polynomial and binary-map verification. Quarter-turn output is encoded with
//! parameterless gates, including the proved scalar word `(S H)^3 = omega I`.
//!
//! Strictly shorter candidates reuse owned input memory-result IDs and report
//! every original block position, ID and source span. Removed tokens are remapped
//! in subsequent effects and CFG edges; effect/access metadata is recomputed.
//! Independent SSA verification admits the complete transformed graph before it
//! is returned. Original syntax, source snapshots and captures remain unchanged
//! for export; optimized executable SSA is separate from that source authority.
//!
//! Work and conservative storage forecasts bound scanning, candidate adapters,
//! provenance copies and memory-remap traversal. These are logical work/allocation
//! budgets, not process-RSS or wall-clock guarantees. Numerical fusion and optional
//! external candidate stages are separate from this exact pass.
use crate::{LanguageError, LinearOptions};

use quest_language::{
	GateKind as G, SourceSpan,
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{self, Place, SlotId, ValueId},
};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy)]
pub struct StructuredQuantumOptions {
	pub compile: CompileLimits,
	pub linear: LinearOptions,
	pub parity: bool,
	pub storage_bytes: usize,
	pub work: usize,
}
impl Default for StructuredQuantumOptions {
	fn default() -> Self {
		Self {
			compile: CompileLimits::default(),
			linear: LinearOptions::default(),
			parity: true,
			storage_bytes: 64 * 1024 * 1024,
			work: 1_000_000,
		}
	}
}
#[derive(Debug, thiserror::Error)]
pub enum StructuredQuantumError {
	#[error(transparent)]
	Language(#[from] LanguageError),
	#[error(transparent)]
	Circuit(#[from] crate::Error),
}
type Result<T> = std::result::Result<T, StructuredQuantumError>;
#[derive(Debug, Clone)]
pub struct StructuredOccurrence {
	pub block: ssa::BlockId,
	pub instruction: usize,
	pub memory: ValueId,
	pub span: Option<SourceSpan>,
}
#[derive(Debug, Clone)]
pub struct StructuredQuantumRewrite {
	pub inputs: Vec<StructuredOccurrence>,
	pub outputs: Vec<ValueId>,
}
#[derive(Debug, Clone)]
pub struct StructuredQuantumReport {
	pub(super) claim: crate::ScopedClaim,
	pub before_gates: usize,
	pub after_gates: usize,
	pub windows: usize,
	pub identities_removed: usize,
	pub inverse_pairs: usize,
	pub resynthesized_windows: usize,
	pub work: usize,
	pub rewrites: Vec<StructuredQuantumRewrite>,
}
impl StructuredQuantumReport {
	const fn new(snapshot: ssa::SnapshotId) -> Self {
		Self {
			claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(snapshot)),
			before_gates: 0,
			after_gates: 0,
			windows: 0,
			identities_removed: 0,
			inverse_pairs: 0,
			resynthesized_windows: 0,
			work: 0,
			rewrites: Vec::new(),
		}
	}

	const fn kind(&self, parity: bool) -> crate::PassClaim {
		if self.identities_removed == 0
			&& self.inverse_pairs == 0
			&& !parity
			&& self.resynthesized_windows > 0
		{
			crate::PassClaim::ExactReplayed
		} else {
			crate::PassClaim::ExactAlgebra
		}
	}

	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wire {
	pub slot: SlotId,
	pub index: usize,
}
#[derive(Clone)]
pub struct ResolvedGate {
	pub gate: G,
	pub arguments: Vec<ValueId>,
	pub parameters: Vec<u64>,
	pub places: Vec<Place>,
	pub wires: Vec<Wire>,
	pub controls: Vec<bool>,
	pub inverse: bool,
	pub span: Option<SourceSpan>,
}
pub struct Context<'a> {
	pub slots: &'a [ssa::Slot],
	pub constants: &'a BTreeMap<ValueId, ScalarValue>,
}
pub struct Budget {
	pub used: usize,
	pub limit: usize,
}
impl Budget {
	pub fn charge(&mut self, amount: usize) -> Result<()> {
		self.used = self
			.used
			.checked_add(amount)
			.ok_or(crate::Error::WorkLimit)?;
		if self.used > self.limit {
			return Err(crate::Error::WorkLimit.into());
		}
		Ok(())
	}
}

mod affine;
mod pass;
mod resolve;

#[cfg(test)]
pub(super) use resolve::normalize;
#[cfg(any(feature = "workers", feature = "synthesis"))]
pub use resolve::{emit, remap};
pub use resolve::{gate, memory_result, resolve, wire};

#[cfg(test)]
pub(super) mod linear;
