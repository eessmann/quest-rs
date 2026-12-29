//! Exact mathematical angle semantics shared by every frontend.

mod bind;
mod error;
mod expr;
#[cfg(feature = "templates")]
mod storage;

pub use error::{Error, ParameterId, Result};
pub use expr::{Angle, AngleExpr, BoundAngleTarget, SymbolicAngle};
