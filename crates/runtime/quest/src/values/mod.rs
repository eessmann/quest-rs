//! Validated scalar value types and checked buffer helpers.
mod buffers;
mod types;

pub use buffers::{bytes_for, matrix_buffer, reserve_vec};
pub use types::{MemoryBudget, Outcome, Probability, QubitCount, Shots};
