//! Common provenance report shared by finite-region optimization passes.
use super::{FusionStatus, LogicalChange};
use crate::{OccurrenceId, ProvenanceGraph, ProvenanceId};
use std::{sync::Arc, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteKind {
	Identity,
	InverseCancellation,
	ExactAngleMerge,
	NumericalFusion,
}
#[derive(Debug, Clone)]
pub struct Rewrite {
	pub kind: RewriteKind,
	/// Immediate history inputs; expand source leaves explicitly through the report graph.
	pub inputs: Vec<ProvenanceId>,
	pub provenance: ProvenanceId,
	pub output: Option<OccurrenceId>,
}
#[derive(Debug, Clone)]
pub struct OptimizationReport {
	pub(super) claim: crate::ScopedClaim,
	pub before_operations: usize,
	pub after_operations: usize,
	pub before_depth: usize,
	pub after_depth: usize,
	pub removed: Vec<ProvenanceId>,
	pub provenance: Arc<ProvenanceGraph>,
	/// Non-product work, including scheduling, proof and provenance.
	pub work: usize,
	pub rewrites: Vec<Rewrite>,
	/// Elapsed time of the compiler pass.
	pub elapsed: Duration,
	/// Distinct padded matrix payloads retained in the returned program.
	pub matrix_bytes: usize,
	/// Peak distinct input, product and scratch matrix bytes in this pass.
	pub peak_matrix_bytes: usize,
	/// Cumulative product work, including rejected or nonfinite results.
	pub matrix_work: usize,
	/// Local limits encountered during numerical fusion. Empty for exact passes.
	pub fusion_status: Option<FusionStatus>,
	/// Numerical fusion reports both estimates, even if no pair was fused.
	/// Exact passes leave this empty.
	pub logical: Option<LogicalChange>,
}
impl OptimizationReport {
	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}

	pub(super) const fn new(
		input: crate::OptimizerSnapshot,
		before: usize,
		depth: usize,
		provenance: Arc<ProvenanceGraph>,
	) -> Self {
		Self {
			before_operations: before,
			after_operations: before,
			before_depth: depth,
			after_depth: depth,
			removed: vec![],
			provenance,
			work: 0,
			rewrites: vec![],
			elapsed: Duration::ZERO,
			matrix_bytes: 0,
			peak_matrix_bytes: 0,
			matrix_work: 0,
			fusion_status: None,
			claim: crate::ScopedClaim::unchanged(input),
			logical: None,
		}
	}
}
