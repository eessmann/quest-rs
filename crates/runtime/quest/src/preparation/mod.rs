//! What every prepared owner shares (ADR-0005): its retained memory and its run identity.
//!
//! - **The ledger** lists a prepared owner's retained memory by resource kind. The
//!   owner walks its plan once into [`Requests`] (ADR-0014). Each request returns a
//!   typed id at once, so the walk builds the prepared ops with their ids in place.
//!   [`Requests::admit`] is preparation admission: pure over one
//!   [`PreparationInputs`] snapshot, it allocates nothing native. The caller reserves
//!   [`Admitted::bytes`], and [`Admitted::materialize`] then only allocates native
//!   handles into [`Pools`], in id order. A collective caller materializes after its
//!   commit point.
//! - **Measured entries** ([`Measured`]) cover Rust capacities known only once
//!   allocated: charged at an upper bound, then only shrunk.
//! - **The stamp** records what run admission compares: environment, width and
//!   register kind ([`Stamp`](stamp::Stamp)), plus the frozen fingerprint for owners whose
//!   resources passed numerical admission ([`NumericalStamp`]). Run admission is pure
//!   and returns a [`NumericalRunToken`] or [`ShapeRunToken`], which native effects require.
//!
//! Per-apply execution cost is not shared here (ADR-0005). Only the preparation
//! report and the caller-owned gate recipe library types are public. Neither
//! a run token nor a measured entry can be named outside `quest`:
//! ```compile_fail,E0603
//! fn forge(token: quest::preparation::NumericalRunToken<'_>) {}
//! ```
//! ```compile_fail,E0603
//! fn build(entry: quest::preparation::Measured<'_, Vec<u8>>) {}
//! ```
//! Inside `quest`, their fields are private to this module, and a run token is neither
//! `Clone` nor `Copy` (checked where it is defined). A run token comes only from run
//! admission, and a measured entry joins its value to the reservation
//! made for it: [`Measured::new`] does both, and [`Measured::holding`] takes over the
//! reservation that a collective admission made with [`Measured::charge`].
mod ledger;
#[cfg(any(test, feature = "qsvt"))]
mod measured;
mod oracle;
mod stamp;

pub use ledger::PreparationReport;
pub use quest_compile::dispatch_recipe::{GateRecipeLibrary, GateRecipeStorage, RecipeLimits};

/// The ledger property's fixtures and checks, for the region walk's own property.
#[cfg(all(test, any(feature = "qsvt", all(feature = "mpi", quest_native_mpi))))]
pub(crate) use ledger::tests as ledger_tests;
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub(crate) use ledger::{Admitted, PreparationInputs};
pub(crate) use ledger::{ChannelId, MatrixId, OracleId, Pools, ProfileMatrices, Requests, ResetId};
#[cfg(feature = "qsvt")]
pub(crate) use measured::{Measured, Retained};
pub(crate) use stamp::{NumericalRunToken, NumericalStamp, RegisterShape};
#[cfg(feature = "qsvt")]
pub(crate) use stamp::{ShapeRunToken, Stamp};
