//! Complete bounded BDM1/P0 and BDM2/P1 physical spaces on affine simplices.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Bounded full physical dimensions and independently verified finite-element formulas"
)]
mod affine_lifting;
pub use affine_lifting::{CanonicalLiftingLimits, CanonicalLiftingResources, CanonicalLiftings};
mod basis;
mod boundary;
pub use boundary::{
	BoundaryExtractionLimits, BoundaryFacetLayout, BoundaryLimits, BoundaryResources,
	BoundaryTimeCoefficient, ConvectionPower, NaturalTractionTimeCoefficient, PolynomialBoundary,
};
mod chart;
mod constraint_qr;
mod constraint_recipe;
mod force_recipe;
mod time_data;
pub use force_recipe::{BoxForceRecipe, ForceRecipeLimits};
pub use time_data::{
	BoxTimeCoefficient, BoxTimeDataLimits, BoxTimeDataResources, BoxTimeDataShard,
	BoxTimeEvaluation,
};
#[cfg(feature = "distributed")]
mod time_collective;
#[cfg(feature = "distributed")]
pub use time_collective::{
	DistributedTimeBoxDrift, DistributedTimeForceResources, DistributedTimePressure,
	PreparedTimeBoxForce,
};
#[cfg(feature = "distributed")]
mod force_collective;
#[cfg(feature = "distributed")]
pub use force_collective::{
	DistributedBoxDrift, DistributedForceLimits, DistributedForceResources, PreparedBoxForce,
};
#[cfg(feature = "distributed")]
mod constraint_pressure;
#[cfg(feature = "distributed")]
pub use constraint_pressure::{
	DistributedPhysicalPressure, DistributedPressureLimits, DistributedPressureResources,
};
#[cfg(feature = "distributed")]
pub use constraint_recipe::{BoxConstraintOutcome, PreparedBoxConstraints};
pub use constraint_recipe::{BoxConstraintRecipe, ConstraintRecipeLimits, ConstraintSourceCosts};
mod mesh;
mod mesh_geometry;
mod mesh_topology;
mod mixed_mesh;
pub use mesh::{
	AffineMeshView, DirichletFacet, PhysicalGeometryKind, PhysicalMeshAttempt, PhysicalMeshLimits,
	PhysicalMeshQueryResources, PhysicalMeshResources, TranslationalPeriodicFacet,
};
pub use mixed_mesh::{ExteriorCondition, ExteriorFacet, MixedAffineMeshView};
mod observables;
mod pressure_observables;
pub use pressure_observables::{BoxBoundarySide, MechanicalTractionLimits};
mod operators;
mod pressure;
use crate::{
	CfdError,
	geometry::simplex::{BoxBoundary, Cell, Face},
};
use basis::Basis;
use chart::mass_apply;
pub use pressure::{GeneralPressureRecovery, PhysicalPressureRecovery, PressureNormalization};

mod space;
pub use space::PhysicalSpace;
use space::{FaceLayout, FacetSample, Point, VolumeSample, dot, reserved};
