//! Finite quantum region construction, admission, binding, and finalized plan invariants.

mod bound;
mod builder;
mod depth;
mod fused;
mod plan;
mod publication;
mod region;
mod snapshot;
mod unitary;
mod validate;

pub use bound::BoundRegion;
pub use builder::QuantumRegionBuilder;
pub use depth::dependency_depths;
pub use fused::{FusedRegion, VerifiedFusionOrder};
pub use plan::RegionPlan;
pub use region::QuantumRegion;
pub use snapshot::{
	BoundSnapshotId, DependencyEdge, DependencyKind, FusedSnapshotId, ProgramLimits,
	RegionSnapshotId, fresh_bound_snapshot_id, fresh_fused_snapshot_id, fresh_snapshot_id,
};
pub use unitary::UnitaryCircuit;
