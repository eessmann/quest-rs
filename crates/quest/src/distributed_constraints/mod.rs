//! Complete constraint coordinates from cell-local mass whitening and distributed CPQR.
//!
//! Dense fill is retained only on physical-row owners. Scalar communication is a
//! charged baseline. Numerical rank and multiplier gauge are explicit, not exact
//! rank proofs or physical pressure certificates. Pivots below the zero threshold
//! are discarded: queries use this numerical truncated factorization, including
//! the reported largest discarded column residual norm. All queries are
//! collective and must occur in the same order on every communicator rank.
#![allow(
	clippy::indexing_slicing,
	clippy::arithmetic_side_effects,
	reason = "Matrix and partition extents are checked at admission; numerical binary64 arithmetic is checked for finiteness at phase boundaries"
)]
mod chart;
mod planning;
mod prepare;
mod types;
mod wire;

pub use chart::ConstraintChart;
pub use types::{
	ChartOutcome, ChartVector, ConstraintLift, ConstraintLimits, ConstraintResources,
	ConstraintShard, MultiplierGauge, MultiplierSolution, RankAmbiguity, RankEvidence, RankPolicy,
};
