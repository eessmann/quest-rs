//! Immutable numerical payloads with optional checked numerical unitary evidence.
//!
//! Numerical evidence never grants exact symbolic inverse or cancellation semantics.

mod channel;
mod error;
mod evidence;
mod operator;
mod policy;
mod storage;

pub use channel::check_channel;
pub(crate) use channel::check_channel_gram;
pub use error::{Error, Result};
pub use evidence::{UnitaryAdmission, UnitaryEvidence};
pub use operator::NumericalOperator;
pub use policy::{MatrixPolicy, allocate};
pub use storage::MatrixStorage;
