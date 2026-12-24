//! Coherent amplitude-tree preparation through uniformly controlled rotations.
//!
//! Möttönen et al., quant-ph/0407010, supplies the Gray-code multiplexor identity.
//! This bounded stored-table baseline charges compilation and elementary gates;
//! binary64 angle construction is not an independent error certificate. It never
//! constructs a dense preparation isometry or a complete gate stream.
mod amplitude;
mod gates;

pub use amplitude::{AmplitudePreparation, PreparationLimits, PreparationResources};
pub use gates::{map_preparation_gate, visit_preparation_gates};
