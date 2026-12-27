//! Bounded exact classical transformations. Results become visible only after re-verification.
#[cfg(test)]
pub(super) mod fixtures;
pub(super) mod indices;
mod linear;
pub use linear::optimize;
pub(super) use linear::{optimize_routines, working_bytes};
pub(super) mod order;
use quest_language::semantic::{CompileLimits, SemanticError};
use quest_language::ssa::SnapshotId;

pub(super) fn table_bytes(
	owner: &quest_language::ssa::VerifiedRoutineProgram,
) -> Result<usize, SemanticError> {
	owner
		.retained_bytes()
		.checked_sub(owner.capture_bytes())
		.ok_or_else(|| SemanticError::invalid("shared capture storage"))
}

pub(super) fn reserve(
	mut limits: CompileLimits,
	bytes: usize,
) -> Result<CompileLimits, SemanticError> {
	limits.storage_bytes = limits.storage_bytes.checked_sub(bytes).ok_or_else(|| {
		SemanticError::limit(
			quest_language::diagnostic::ResourceKind::StorageBytes,
			bytes,
			limits.storage_bytes,
			"working storage budget exceeded",
		)
	})?;
	Ok(limits)
}

/// Independent hard limits for analysis and the returned executable representation.
#[derive(Debug, Clone, Copy)]
pub struct OptimizationLimits {
	pub compile: CompileLimits,
	pub work: usize,
	pub rounds: usize,
	pub storage_bytes: usize,
}
impl Default for OptimizationLimits {
	fn default() -> Self {
		Self {
			compile: CompileLimits::default(),
			work: 10_000_000,
			rounds: 256,
			storage_bytes: 64 * 1024 * 1024,
		}
	}
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptimizationReport {
	claim: crate::ScopedClaim,
	pub constants_folded: usize,
	pub branches_simplified: usize,
	pub unreachable_blocks_removed: usize,
	pub common_expressions_removed: usize,
	pub dead_instructions_removed: usize,
	pub analysis_rounds: usize,
	pub work: usize,
}
impl OptimizationReport {
	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}

	const fn new(snapshot: SnapshotId) -> Self {
		Self {
			claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(snapshot)),
			constants_folded: 0,
			branches_simplified: 0,
			unreachable_blocks_removed: 0,
			common_expressions_removed: 0,
			dead_instructions_removed: 0,
			analysis_rounds: 0,
			work: 0,
		}
	}
}
pub(super) struct Budget {
	remaining: usize,
	limit: usize,
}
impl Budget {
	pub fn tick(&mut self) -> Result<(), SemanticError> {
		self.remaining = self.remaining.checked_sub(1).ok_or_else(|| {
			SemanticError::limit(
				quest_language::diagnostic::ResourceKind::OptimizationWork,
				self.limit.saturating_add(1),
				self.limit,
				"optimization work budget exceeded",
			)
		})?;
		Ok(())
	}
}
pub(super) fn scalar_equal(
	left: quest_language::classical::ScalarValue,
	right: quest_language::classical::ScalarValue,
) -> bool {
	use quest_language::classical::ScalarType;
	if left.ty() != right.ty() {
		return false;
	}
	match left.ty() {
		ScalarType::Bool => left.to_bool() == right.to_bool(),
		ScalarType::Float(_) => left.to_f64().map(f64::to_bits) == right.to_f64().map(f64::to_bits),
		_ => left.raw_bits() == right.raw_bits(),
	}
}
