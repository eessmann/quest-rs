//! Bounded whole-circuit history solve. This simulator is an explicit reference backend.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Finite scales are checked before use and residuals after execution"
)]

mod config;
mod runner;

pub use config::{RhsPreparation, SolveBackend, SolveBudget, SolveReport, SolveTimings};
pub use runner::{
	solve_history, solve_history_with_backend, solve_history_with_reference_spectrum,
};
