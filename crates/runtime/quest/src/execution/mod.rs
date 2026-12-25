//! Prepare and execute finite regions and structured programs on `QuEST`.
mod channel;
mod controls;
mod gate;
mod matrix;
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
mod region;
mod structured;

pub use channel::{prepare_kraus, reset_channel};
pub use controls::{NativeControls, control_profile, quantum_controls};
pub use gate::{apply_action, execute_recipe};
#[cfg(feature = "qsvt")]
pub use matrix::native_matrix;
pub use matrix::{
	MatrixDispatch, MatrixUpload, NativeMatrix, admit_native_unitary, execute_matrix,
};
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub use region::{AdmittedPlan, PreparedRegion};
pub use structured::{Preparable, PreparedProgram, SampleResult};
