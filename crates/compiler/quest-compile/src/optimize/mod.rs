//! Finite-region transformations and their common provenance report.
mod exact;
mod fusion;
mod linear;
mod numerical;
mod parity;
mod replay;
mod report;
mod terminal;

pub use exact::{ExactOptions, ExactPasses};
pub use fusion::{FusedRegion, FusionStatus};
pub use linear::{
	Cnot, LinearCandidateStrategy, LinearOptions, LinearPasses, LinearReport, LinearRewrite,
	LinearSynthesis, synthesize_cnot,
};
pub use numerical::{
	FusionOptions, LogicalChange, LogicalEstimate, NumericalPasses, SimulatorProfile,
};
pub use parity::{
	AffinePhaseOperation, BoundParityPasses, ParityOptions, ParityPasses, ParityReport,
	ParitySynthesis, fold_parity, fold_parity_candidate, replayed_parity,
};
pub use replay::{BoundReplay, SourceBinding};
pub use report::{OptimizationReport, Rewrite, RewriteKind};
pub use terminal::*;

use crate::ProvenanceGraph;
use quest_language::{GateKind, gates::Axis};
use std::sync::Arc;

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
