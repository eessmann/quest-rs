//! Complete quadratic dynamics built from exact shared `MathCore` polynomials.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Bounded coefficient indices and finite checked numerical formulas"
)]

mod evidence;
mod ode;
mod snapshot;

pub use evidence::{CoefficientEvidence, ScalingEvidence};
pub use ode::{CoefficientTerm, PolynomialOde};
pub(crate) use snapshot::snapshot_quadratic;
pub use snapshot::{PolynomialEvidence, PolynomialProduct, PolynomialSnapshot, SnapshotEvidence};
