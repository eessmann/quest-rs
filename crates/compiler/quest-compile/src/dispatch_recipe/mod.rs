//! Pure description of the native dispatch and numerical preparation used by the facade.
//! Counts describe API calls and payloads, not backend kernels or allocator peaks.
mod gate;
mod inventory;
mod library;
mod matrix;
mod oracle;

pub use gate::{DispatchStep, GateDecomposition, GateRecipe, NativeDispatch, PrimitiveGate};
pub use inventory::{PreparedRecipeInventory, RecipeLimits};
pub use library::{GateRecipeKey, GateRecipeLibrary, GateRecipeStorage};
pub use matrix::{MatrixKey, MatrixRecipe, MatrixTable};
pub use oracle::{
	OracleProfile, discover_oracle_profiles, discover_oracle_profiles_with_limits,
	oracle_profile_storage_bytes,
};
