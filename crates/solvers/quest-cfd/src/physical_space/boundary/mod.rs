//! Bounded complete polynomial-time lifting in original broken physical coordinates.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Admission bounds all complete physical arrays and finite quadrature arithmetic"
)]

mod assembly;
mod extraction;
mod types;

pub use types::{
	BoundaryExtractionLimits, BoundaryFacetLayout, BoundaryLimits, BoundaryResources,
	BoundaryTimeCoefficient, ConvectionPower, NaturalTractionTimeCoefficient, PolynomialBoundary,
};
