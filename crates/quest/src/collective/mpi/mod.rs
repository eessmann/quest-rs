//! The MPI adapter and the MPI owners, with rsmpi's ABI checked against `QuEST`'s MPI.
//!
//! All ranks must open matching collective steps in the same order on each
//! communicator. Separate MPI contexts isolate application messages, the step's
//! agreements and exchanges, and `QuEST`'s own communication. Only borrowed message
//! views can cross threads.
//!
//! Runtime owners and communicators cannot cross threads:
//! ```compile_fail
//! let runtime = quest::collective::MpiRuntime::initialize().unwrap();
//! std::thread::spawn(move || drop(runtime));
//! ```
//! Communicator ownership also remains on the initializing thread:
//! ```compile_fail
//! let runtime = quest::collective::MpiRuntime::initialize().unwrap();
//! let communicator = runtime.world().unwrap();
//! std::thread::scope(|scope| { scope.spawn(move || drop(communicator)); });
//! ```
//! A borrowed view cannot outlive its communicator:
//! ```compile_fail
//! let runtime = quest::collective::MpiRuntime::initialize().unwrap();
//! let communicator = runtime.world().unwrap();
//! let view = communicator.threaded();
//! drop(communicator);
//! view.send(&[], 0, 0).unwrap();
//! ```
mod communicator;
mod lane;
mod runtime;

pub use communicator::{MpiCommunicator, SharedMemoryTopology};
pub use lane::{MpiCollectiveLane, MpiMessageStatus, MpiThreadView};
pub use runtime::MpiRuntime;
pub use runtime::abort_outside_step;

use ::mpi::{
	collective::SystemOperation, topology::SimpleCommunicator, traits::CommunicatorCollectives,
};

use super::step::{FRAME_WORDS, Transport};
use super::{Committed, Effect, Rejection, Step};
use std::fmt::Display;

pub mod sealed {
	/// Owners whose steps run over MPI, and so may exchange.
	pub trait MpiScope {}
}
use sealed::MpiScope;

/// The coordination handles one step needs, copied into its engine.
///
/// Both contexts are thread-shared handles only because the runtime requires
/// `MPI_THREAD_MULTIPLE`; the step itself never leaves its owner's thread.
#[derive(Clone, Copy)]
pub struct Coordination<'c> {
	/// The context of every agreement.
	agreements: quest_sys::mpi::ThreadShared<'c>,
	/// The context of every exchange's point-to-point traffic.
	transport: quest_sys::mpi::ThreadShared<'c>,
	rank: usize,
	ranks: usize,
}
impl Coordination<'_> {
	pub(crate) const fn rank(self) -> usize {
		self.rank
	}
	pub(crate) const fn ranks(self) -> usize {
		self.ranks
	}
	/// One agreement: a single fixed-size `MPI_MIN` all-reduce.
	pub(crate) fn reduce_min(self, words: [u64; FRAME_WORDS]) -> [u64; FRAME_WORDS] {
		let mut reduced = [0_u64; FRAME_WORDS];
		self.agreements.communicator().all_reduce_into(
			&words[..],
			&mut reduced[..],
			SystemOperation::min(),
		);
		reduced
	}
}

fn rank_count(communicator: &SimpleCommunicator) -> (usize, usize) {
	use ::mpi::traits::Communicator as _;
	(
		usize::try_from(communicator.rank()).unwrap_or(0),
		usize::try_from(communicator.size()).unwrap_or(0),
	)
}

impl<S: MpiScope + ?Sized> Step<'_, S> {
	/// Hand-written communication besides the step's agreements, such as routing
	/// records between ranks. This is the only way to reach the lane before the
	/// commit point.
	///
	/// An agreement runs first, so no rank enters the exchange while a peer has left
	/// the step. A failure inside the exchange is a job abort, because peers may be
	/// blocked mid-exchange. Once the exchange has returned on a rank, no peer waits
	/// on that rank, so its later failures are rejections like any other.
	///
	/// # Errors
	/// A rejection at the pre-exchange agreement.
	pub fn exchange<T, E>(
		&mut self,
		exchange: impl FnOnce(&mut MpiCollectiveLane<'_>) -> Result<T, E>,
	) -> Result<T, E>
	where
		E: From<Rejection> + Display,
	{
		self.enter_exchange()?;
		let Transport::Mpi(coordination) = self.engine.transport() else {
			self.engine.abort("an exchange needs the MPI adapter")
		};
		let mut lane = MpiCollectiveLane::new(coordination, self.engine.identity());
		match exchange(&mut lane) {
			Ok(value) => Ok(value),
			Err(error) => self
				.engine
				.abort(format!("failure inside an exchange: {error}")),
		}
	}
}

impl<S: MpiScope + ?Sized> Effect<'_, S> {
	/// The exchange lane, for data movement in the native effect.
	pub fn lane(&mut self) -> MpiCollectiveLane<'_> {
		let Transport::Mpi(coordination) = self.transport else {
			self.abort("an exchange needs the MPI adapter")
		};
		MpiCollectiveLane::new(coordination, self.identity())
	}
}

/// Open one step on an MPI owner.
pub fn run<S: ?Sized, U, E>(
	counter: &std::cell::Cell<u64>,
	coordination: Coordination<'_>,
	operation: super::Operation,
	touches: &[super::Sequence],
	admission: impl for<'s> FnOnce(&mut Step<'s, S>) -> Result<Committed<'s, U>, E>,
) -> Result<U, E>
where
	E: From<Rejection> + Display,
{
	super::step::run(
		&super::StepContext {
			counter,
			transport: Transport::Mpi(coordination),
		},
		operation,
		touches,
		admission,
	)
}
