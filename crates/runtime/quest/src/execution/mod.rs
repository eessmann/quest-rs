//! Prepare and execute finite regions and structured programs on `QuEST`.
mod channel;
mod controls;
mod gate;
mod matrix;
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "consumed by the coordinated prepared runtime switch"
	)
)]
mod profiles;
#[cfg_attr(
	not(any(test, feature = "qsvt", all(feature = "mpi", quest_native_mpi))),
	expect(
		dead_code,
		reason = "CPU schedule consumer joins at the coordinated compiler switch"
	)
)]
mod region;
mod structured;

pub use channel::{ChannelUpload, reset_channel};
pub use controls::{NativeControls, control_profile, quantum_controls};
pub use gate::{apply_action, execute_recipe};
#[cfg(feature = "qsvt")]
pub use matrix::native_matrix;
pub use matrix::{
	MatrixDispatch, MatrixUpload, NativeMatrix, admit_native_unitary, execute_matrix,
};
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub use region::{AdmittedPlan, PreparedRegion};
#[cfg(all(feature = "mpi", quest_native_mpi))]
#[cfg_attr(
	not(test),
	expect(
		unused_imports,
		reason = "the private job connects preparation in #212"
	)
)]
#[expect(
	clippy::redundant_pub_crate,
	reason = "keep coherent admission private across the upcoming job switch"
)]
pub(crate) use structured::coherent;
pub use structured::{Preparable, PreparedProgram, SampleResult};

#[cfg(all(test, feature = "qsvt"))]
pub use region::closed::{ClosedCalls, RoutineWork, committed};
