//! Prepared whole matching unitaries on arbitrary flag/color/failure states.
#[cfg(all(feature = "mpi", quest_native_mpi))]
mod batched;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod collective;
mod layout;
mod local;
mod local_batch;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub mod preprocess;
mod shape;
#[cfg(all(feature = "mpi", quest_native_mpi))]
mod staging;

pub use layout::MatchingAdmission;
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub(in crate::qsvt) use layout::read_local;
pub(in crate::qsvt) use layout::{MatchingLayout, bit, occupy};
pub use local::PreparedMatching;
pub use shape::MatchingShape;

use super::Result;
use super::source_transform::PreparedSource;
use crate::{Environment, collective::ExecutionContext, preparation::Retained};
use quest_qsvt::matching::MatchingShard;

/// An execution context that can apply a matching, and the owner that does it there.
pub trait MatchingContext: ExecutionContext {
	type Matching<'r>: PreparedSource<'r, Context = Self>
	where
		Self: 'r;
}
impl MatchingContext for Environment {
	type Matching<'r> = PreparedMatching<'r>;
}

impl Retained for MatchingShard {
	fn retained_bytes(&self) -> crate::Result<usize> {
		self.storage_bytes().map_err(|_| crate::Error::Overflow)
	}
}
