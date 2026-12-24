//! Checked native matrix deployment and conservative simultaneous storage evidence.
//!
//! Counts use `QuEST`'s signed 64-bit indices; MPI byte frames use signed 32-bit
//! counts. Budgets include caller-declared concurrent resources and every rank
//! sharing a node. This is capacity evidence, not a performance certificate.
mod chunks;
mod matrix;

pub use chunks::CountChunks;
pub use matrix::{MatrixAdmission, MatrixKind, MatrixRequest};
pub(crate) use matrix::{admit_dense_partition, matrix_elements};
#[cfg(feature = "qsvt")]
pub(crate) use matrix::power;
