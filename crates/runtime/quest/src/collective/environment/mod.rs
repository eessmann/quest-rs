//! Collective state-vector execution backed by the installed MPI-enabled `QuEST`.
//!
//! Enable Cargo feature `mpi` and select a native build with MPI and SUBCOMM.
//! Every operation is one collective step on the environment's communicator, so
//! every participating rank must call these operations in matching order. Each
//! operation's admission is agreed before native entry: any rank's failure is a
//! rejection on every rank. Native failures abort the distributed job because
//! ordered cleanup can no longer be guaranteed. Application messages use a
//! separate rsmpi communicator and can continue after this environment is dropped.
//!
//! The environment borrows its communicator:
//! ```compile_fail
//! use quest::collective::{CollectiveEnvironment, MpiRuntime};
//! let runtime = MpiRuntime::initialize().unwrap();
//! let comm = runtime.world().unwrap();
//! let env = CollectiveEnvironment::builder(&comm).build().unwrap();
//! drop(comm);
//! env.state_vector(quest::QubitCount::new(2).unwrap()).unwrap();
//! ```
//! Registers keep their environment alive:
//! ```compile_fail
//! use quest::collective::{CollectiveEnvironment, MpiRuntime};
//! let runtime = MpiRuntime::initialize().unwrap();
//! let comm = runtime.world().unwrap();
//! let env = CollectiveEnvironment::builder(&comm).build().unwrap();
//! let mut register = env.state_vector(quest::QubitCount::new(2).unwrap()).unwrap();
//! drop(env);
//! register.init_zero().unwrap();
//! ```
//! Prepared caches also borrow their owner:
//! ```compile_fail,E0505
//! use quest::collective::{CollectiveEnvironment, MpiRuntime};
//! let runtime = MpiRuntime::initialize().unwrap();
//! let comm = runtime.world().unwrap();
//! let env = CollectiveEnvironment::builder(&comm).build().unwrap();
//! let region = quest::QuantumRegionBuilder::new(2, 0).unwrap().finish().unwrap();
//! let plan = quest::Program::from_region(region, &[]).unwrap()
//!     .verify().unwrap().lower().unwrap().plan().unwrap();
//! let prepared = env.prepare_coherent(plan).unwrap();
//! drop(env);
//! let _ = prepared.plan();
//! ```
//! Owners and resources remain on the initializing thread:
//! ```compile_fail
//! use quest::collective::{CollectiveEnvironment, MpiRuntime};
//! let runtime = MpiRuntime::initialize().unwrap();
//! let comm = runtime.world().unwrap();
//! let env = CollectiveEnvironment::builder(&comm).build().unwrap();
//! std::thread::scope(|scope| { scope.spawn(move || drop(env)); });
//! ```
mod builder;
mod program;
mod register;

pub use builder::CollectiveEnvironmentBuilder;
pub use program::PreparedCoherentProgram;
pub use register::CollectiveRegister;

use super::{
	Committed, ExecutionContext, NodePlacement, Operation, Rejection, Sequence, Step,
	context::sealed::Native,
	mpi::{MpiCommunicator, MpiThreadView, sealed::MpiScope},
};
use crate::{
	EnvironmentView, Error, Executable, Program, QubitCount, Register, Result, StateVector,
	environment::{Reservation, RuntimeResources},
	error::BackendResult,
	preparation::GateRecipeLibrary,
};
use std::fmt::Display;

/// Opaque accounting lease for caller-owned application storage.
///
/// This guard borrows its environment and releases its local charge on drop.
/// It does not allocate caller storage, inspect it or enforce an allocator quota.
/// Keep it alive for the complete external owner's retained lifetime; native
/// rank/node admission includes the charge in already allocated application bytes.
#[must_use = "Dropping this guard releases the external storage accounting charge"]
pub struct CollectiveReservation<'env> {
	_reservation: Reservation<'env>,
	bytes: usize,
}
impl CollectiveReservation<'_> {
	/// The admitted local byte declaration, excluding allocator bookkeeping.
	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.bytes
	}
}

/// Unique collective runtime owner. Its borrowed resources must drop first.
///
/// This owner exposes coherent state-vector execution only. Structured SSA,
/// measurement, reset, noise, distributed solve, and full-state gathering are
/// deliberately outside this interface. Subgroups may execute different plans.
/// Dropping it is a collective teardown step whose native effect finalizes `QuEST`.
pub struct CollectiveEnvironment<'comm, 'runtime> {
	pub(crate) resources: RuntimeResources,
	pub(super) communicator: &'comm MpiCommunicator<'runtime>,
	pub(super) placement: NodePlacement,
	pub(super) identity: Sequence,
}
impl MpiScope for CollectiveEnvironment<'_, '_> {}
impl Native for CollectiveEnvironment<'_, '_> {
	fn resources(&self) -> &RuntimeResources {
		&self.resources
	}
	fn placement(&self) -> NodePlacement {
		self.placement
	}
}
impl<'comm, 'runtime> ExecutionContext for CollectiveEnvironment<'comm, 'runtime> {
	type Register<'r>
		= CollectiveRegister<'r, 'comm, 'runtime>
	where
		Self: 'r;

	fn step<U, E>(
		&self,
		operation: Operation,
		touches: &[Sequence],
		admission: impl for<'s> FnOnce(&mut Step<'s, Self>) -> std::result::Result<Committed<'s, U>, E>,
	) -> std::result::Result<U, E>
	where
		E: From<Rejection> + Display,
	{
		super::mpi::run(
			self.communicator.counter(),
			self.communicator.coordination(),
			operation,
			touches,
			admission,
		)
	}
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	#[must_use]
	pub const fn builder(
		communicator: &'comm MpiCommunicator<'runtime>,
	) -> CollectiveEnvironmentBuilder<'comm, 'runtime> {
		CollectiveEnvironmentBuilder::new(communicator)
	}
	#[must_use]
	pub const fn view(&self) -> EnvironmentView<'_> {
		EnvironmentView {
			resources: &self.resources,
		}
	}
	/// Borrow the communicator retained by this environment. The borrow cannot
	/// outlive the environment's communicator/runtime owners. Steps on the bare
	/// communicator and on this environment share one order.
	#[must_use]
	pub const fn communicator(&self) -> &'comm MpiCommunicator<'runtime> {
		self.communicator
	}
	/// Where this environment's ranks sit on nodes.
	#[must_use]
	pub const fn node_placement(&self) -> NodePlacement {
		self.placement
	}
	/// The sequence number of the step that built this environment.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.identity
	}
	/// Charge externally owned application storage while its owner is retained.
	///
	/// Every rank calls in the same collective order. Local byte declarations
	/// may legitimately differ; any local overflow/budget failure rejects all
	/// ranks and releases successful peer charges. This accounts declared bytes
	/// against the environment budget; it does not allocate or inspect storage.
	/// Node placement/capacity remains the consuming operation's admission duty.
	/// # Errors
	/// A rejection: local budget overflow on any rank.
	pub fn reserve_external_bytes(&self, local_bytes: usize) -> Result<CollectiveReservation<'_>> {
		self.step(Operation::ReserveExternalBytes, &[], |step| {
			let reservation = self.resources.reserve(local_bytes)?;
			step.commit(reservation, |reservation, _| {
				Ok(CollectiveReservation {
					_reservation: reservation,
					bytes: local_bytes,
				})
			})
		})
	}
	#[must_use]
	pub fn messages(&self) -> MpiThreadView<'_> {
		self.communicator.threaded()
	}
	#[must_use]
	pub const fn rank(&self) -> i32 {
		self.communicator.rank()
	}
	#[must_use]
	pub const fn size(&self) -> i32 {
		self.communicator.size()
	}
	/// Allocate collectively after every rank admits its conservative full-state budget.
	/// # Errors
	/// A rejection: mismatched widths or insufficient storage on any rank.
	pub fn state_vector(
		&self,
		count: QubitCount,
	) -> Result<CollectiveRegister<'_, 'comm, 'runtime>> {
		self.step(Operation::StateVector, &[], |step| {
			step.require_equal(&u64::try_from(count.get()).unwrap_or(u64::MAX).to_le_bytes());
			if count.dimension() < step.ranks() {
				return Err(Error::Value(
					"distributed register requires at least one amplitude per rank",
				));
			}
			let admission = Register::<StateVector>::admit_allocation(&self.resources, count)?;
			step.commit(admission, |admission, effect| {
				Ok(CollectiveRegister {
					inner: Register::allocate_admitted(admission, count)?,
					environment: self,
					id: effect.sequence(),
				})
			})
		})
	}
	/// Allocate a forced distributed CPU state using per-rank state/workspace
	/// accounting. Initialization and observation remain local to each partition.
	/// # Errors
	/// A rejection: mismatched widths, GPU execution or insufficient local storage.
	pub fn state_vector_local(
		&self,
		count: QubitCount,
	) -> Result<CollectiveRegister<'_, 'comm, 'runtime>> {
		self.step(Operation::StateVectorLocal, &[], |step| {
			step.require_equal(&u64::try_from(count.get()).unwrap_or(u64::MAX).to_le_bytes());
			let admission = self.admit_state_vector_local(count, step.ranks())?;
			step.commit(admission, |admission, effect| {
				Ok(CollectiveRegister {
					inner: Register::allocate_admitted(admission, count)?,
					environment: self,
					id: effect.sequence(),
				})
			})
		})
	}
	/// Admission of one [`Self::state_vector_local`] register, for an owner that
	/// allocates its own in its preparation step's effect.
	pub(crate) fn admit_state_vector_local(
		&self,
		count: QubitCount,
		ranks: usize,
	) -> Result<Reservation<'_>> {
		if self.resources.capabilities().gpu {
			return Err(Error::Unsupported(
				"local-partition state allocation on GPU",
			));
		}
		if count.dimension() < ranks {
			return Err(Error::Value(
				"distributed register requires an amplitude per rank",
			));
		}
		let entries = count
			.dimension()
			.checked_div(ranks)
			.ok_or(Error::Overflow)?;
		self.resources
			.reserve(crate::values::bytes_for(entries, 4)?)
	}
	/// Prepare a common executable program with a static coherent MPI schedule.
	/// Runtime inputs, branching and irreversible quantum effects are rejected
	/// collectively before native allocation: only [`Environment::prepare`](crate::Environment::prepare)
	/// interprets them.
	/// # Errors
	/// A rejection: unsupported effects, unequal payloads or any rank's admission failure.
	pub fn prepare_coherent(
		&self,
		program: Program<Executable>,
	) -> Result<PreparedCoherentProgram<'_, 'comm, 'runtime>> {
		self.prepare_coherent_using(program, None)
	}

	/// Prepare with this rank's library of pure gate decompositions. Its
	/// contents and growth limits can differ between ranks. Each owner
	/// still admits the common native schedule independently.
	///
	/// # Errors
	/// As for [`Self::prepare_coherent`]. Rejection can leave valid entries
	/// in a local library.
	pub fn prepare_coherent_with_library(
		&self,
		program: Program<Executable>,
		library: &mut GateRecipeLibrary,
	) -> Result<PreparedCoherentProgram<'_, 'comm, 'runtime>> {
		self.prepare_coherent_using(program, Some(library))
	}
}

/// Dropping the environment is a teardown step whose native effect finalizes `QuEST`.
/// Destroy every native resource first: finalizing with a live resource aborts the job.
impl Drop for CollectiveEnvironment<'_, '_> {
	fn drop(&mut self) {
		let teardown: Result<()> = self.step(Operation::DropEnvironment, &[], |step| {
			step.commit((), |(), _| {
				quest_sys::mpi::drop_quest().context("finalizing collective environment")
			})
		});
		if let Err(error) = teardown {
			super::mpi::abort_outside_step(format!("environment teardown was rejected: {error}"));
		}
	}
}
