//! Environment ownership, native initialization, capabilities and reservations.
mod builder;
mod lifecycle;

pub use builder::{Capabilities, EnvironmentBuilder, ExecutionMode};
pub use lifecycle::{Environment, EnvironmentView, Reservation, RuntimeResources};
