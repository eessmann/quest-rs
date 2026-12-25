//! Independent dense matrix materialization for coherent circuits and oracles.
mod reference;

pub use reference::{materialize_oracle, materialize_program};
