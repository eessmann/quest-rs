//! Finite-region transformations and their common provenance report.
mod exact;
mod fusion;
mod linear;
mod numerical;
mod parity;
mod replay;
mod terminal;

pub use exact::{ExactOptions, ExactPasses};
pub use fusion::FusionStatus;
pub use linear::{
	Cnot, LinearCandidateStrategy, LinearOptions, LinearPasses, LinearReport, LinearRewrite,
	LinearSynthesis, synthesize_cnot,
};
pub use numerical::{
	FusionOptions, LogicalChange, LogicalEstimate, NumericalPasses, SimulatorProfile,
};
pub use parity::{
	AffinePhaseOperation, BoundParityPasses, ParityOptions, ParityPasses, ParityReport,
	ParitySynthesis, fold_parity, fold_parity_candidate,
};
pub use terminal::*;

use crate::{OccurrenceId, ProvenanceGraph, ProvenanceId};
use quest_language::{GateKind, gates::Axis};
use std::{sync::Arc, time::Duration};

/// Publish a verified symbolic replacement with the source's binding obligations.
/// The caller supplies the guarantee established by its own rule or verifier.
pub fn publish_region(
	source: &crate::QuantumRegion,
	output: Vec<crate::Occurrence>,
	provenance: &Arc<ProvenanceGraph>,
	kind: crate::PassClaim,
) -> crate::Result<(crate::QuantumRegion, crate::ScopedClaim)> {
	let program = crate::QuantumRegion::from_parts(
		source.owner(),
		source.num_qubits(),
		source.num_bits(),
		source.parameter_storage().clone(),
		output,
		source.explicit_edges().clone(),
		source.limits(),
		Arc::clone(provenance),
	)?;
	let claim =
		crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Region(source.snapshot_id()))
			.changed(
				crate::OptimizerSnapshot::Region(program.snapshot_id()),
				kind,
			);
	Ok((program, claim))
}

/// Gates known to commute with rotations around one Pauli axis on the same
/// target. Intrinsic controls have to be separated before applying this rule.
const fn axis(kind: GateKind) -> Option<Axis> {
	use GateKind as G;
	match kind {
		G::X | G::Rx | G::Sx | G::Sxdg => Some(Axis::X),
		G::Y | G::Ry => Some(Axis::Y),
		G::Z | G::Rz | G::S | G::Sdg | G::T | G::Tdg | G::Phase => Some(Axis::Z),
		G::Id | G::H | G::Swap | G::U | G::GlobalPhase | G::Cx | G::Cy | G::Cz | G::Ccx => None,
	}
}

/// A structural proof shared by the symbolic, SSA and bound passes.
pub const fn diagonal(kind: GateKind) -> bool {
	matches!(kind, GateKind::Id | GateKind::GlobalPhase | GateKind::Cz)
		|| matches!(axis(kind), Some(Axis::Z))
}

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
	claim: crate::ScopedClaim,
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

	const fn new(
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
