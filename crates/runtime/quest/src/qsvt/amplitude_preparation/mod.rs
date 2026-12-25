//! Coherent preparation from contiguous, genuinely local amplitude partitions.
//!
//! Only owned coefficient tables and bounded transport buffers persist. Scalar
//! coefficient delivery is a charged baseline, not a logarithmic gate-count claim.
mod owner;
mod prepare;
mod shard;
mod tree;
mod wire;

pub use owner::PreparedAmplitudes;
pub use prepare::PreparationOutcome;
use shard::Level;
pub use shard::{AmplitudeShard, DistributedPreparationLimits, DistributedPreparationResources};
