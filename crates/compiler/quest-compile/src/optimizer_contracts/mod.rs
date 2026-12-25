//! Immutable optimizer admission, budget, and cost contracts.
//! The native score predicts preferences; it is not a wall-clock estimate.

mod budget;
mod claim;
mod cost;
mod optimizer;
mod options;
mod projection;

pub use budget::*;
pub use claim::{PassClaim, ScopedClaim};
pub use cost::*;
pub use optimizer::{
	OptimizationOutcome, Optimizer, OptimizerInput, OptimizerInputKind, OptimizerSnapshot,
	StopReason,
};
pub use options::{ApproximationBudget, ApproximationMode, OptimizationOptions};
pub use projection::validate_mandatory_projection;
