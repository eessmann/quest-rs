//! Bounded complete BDM1/P0 DG on Cartesian simplex meshes in two and three dimensions.
//!
//! Every coefficient index is bounded by validated mesh dimensions. Floating-point
//! arithmetic follows the displayed quadrature formulas without forced FMA changes.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::manual_midpoint
)]

mod boundary;
mod mesh;
mod operators;
mod pressure;
#[cfg(test)]
mod tests;

pub use boundary::{BoundaryFacet, PeriodicFacets, PressureProbeLimits};
pub use mesh::BoxBoundary;
pub(crate) use mesh::{Cell, Face, make_face, mesh, physical_cell};
pub use operators::SimplexBdm;
pub use pressure::SimplexPressureRecovery;
