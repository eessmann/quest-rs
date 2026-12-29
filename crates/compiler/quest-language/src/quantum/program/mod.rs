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
#[cfg(test)]
pub(crate) use builder::Records;
pub use depth::dependency_depths;
pub use fused::VerifiedFusionOrder;
pub use plan::RegionPlan;
pub(crate) use region::Bindings;
pub use region::QuantumRegion;
pub(crate) use snapshot::fresh_program_owner;
pub use snapshot::{
	BoundSnapshotId, DependencyEdge, DependencyKind, FusedSnapshotId, ProgramLimits,
	RegionSnapshotId, fresh_bound_snapshot_id, fresh_fused_snapshot_id, fresh_snapshot_id,
};
pub use unitary::UnitaryCircuit;
