//! Immutable optimizer admission, budget, and cost contracts.
//! The native score predicts preferences; it is not a wall-clock estimate.

mod budget;
mod claim;
mod cost;
mod options;
mod portable;
mod projection;
mod target;

pub use budget::*;
pub use claim::{
	OptimizerSnapshot, PassClaim, PersistedSnapshot, PortableClaimEntry, PortableClaimKind,
	PortableProvenance, PortableScopedClaim, ScopedClaim, TargetSnapshotId,
	fresh_target_snapshot_id,
};
pub use cost::*;
pub use options::{ApproximationBudget, ApproximationMode, TargetOptions};
pub use portable::{
	CostLabel, PortableObjective, PortableOptimizer, PortableOptions, PortableOutcome,
	PortableScore, PortableSearchReport,
};
pub use projection::validate_mandatory_projection;
pub use target::{
	__compile_fused_for_runtime, RegionOptimizerInput, RegionTarget, RuntimeFusedProgram,
	StopReason, StructuredOptimizerInput, StructuredTarget, TargetOptimizationReport,
	TargetOptimizer, TargetPlanRef, TargetProgram, TargetPublication, TargetRegion,
	TargetRegionRef, TargetSkippedStage,
};
