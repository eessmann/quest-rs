//! The MPI communicator owner, which holds its own sequence counter.
use super::{
	Coordination, MpiRuntime, MpiThreadView, rank_count, runtime::abort_outside_step,
	sealed::MpiScope,
};
use crate::collective::{Committed, Operation, Rejection, Sequence, Step};
use crate::{Error, Result};
use ::mpi::{
	collective::SystemOperation,
	topology::{Color, SimpleCommunicator},
	traits::{Communicator, CommunicatorCollectives, Root},
};
use std::{cell::Cell, fmt::Display};

/// Owned rsmpi contexts borrowing their admitted runtime. A scoped job
/// needs only the agreement, exchange and `QuEST` contexts.
///
/// Every collective step on this communicator, including those of every
/// `CollectiveEnvironment` over it, shares one sequence counter, so they share one
/// order. Creating, splitting, duplicating and dropping a communicator are steps.
pub struct MpiCommunicator<'runtime> {
	application: Option<SimpleCommunicator>,
	coordination: SimpleCommunicator,
	transport: SimpleCommunicator,
	pub(crate) quest: SimpleCommunicator,
	runtime: &'runtime MpiRuntime,
	steps: Cell<u64>,
	identity: Sequence,
	rank: i32,
	size: i32,
}
impl MpiScope for MpiCommunicator<'_> {}

/// Placement within the shared-memory domain of an admitted communicator.
/// Leader ranks are relative to that communicator, including after a split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedMemoryTopology {
	pub leader_rank: i32,
	pub local_rank: i32,
	pub local_size: i32,
	pub processor_name: String,
}

fn fatal_errors(communicator: SimpleCommunicator) -> Result<SimpleCommunicator> {
	quest_sys::mpi::set_fatal_errors(&communicator).map_err(|source| Error::Backend {
		operation: "installing MPI's fatal error handler",
		source,
	})?;
	Ok(communicator)
}

impl<'runtime> MpiCommunicator<'runtime> {
	/// Duplicate `source` into isolated contexts inside a native effect.
	pub(super) fn from_source(
		runtime: &'runtime MpiRuntime,
		source: &SimpleCommunicator,
		identity: Sequence,
		application_messages: bool,
	) -> Result<Self> {
		let quest = fatal_errors(source.duplicate())?;
		let coordination = fatal_errors(source.duplicate())?;
		let transport = fatal_errors(source.duplicate())?;
		let application = application_messages
			.then(|| fatal_errors(source.duplicate()))
			.transpose()?;
		runtime.communicators.set(
			runtime
				.communicators
				.get()
				.checked_add(1)
				.ok_or(Error::Overflow)?,
		);
		Ok(Self {
			rank: source.rank(),
			size: source.size(),
			application,
			coordination,
			transport,
			quest,
			runtime,
			steps: Cell::new(0),
			identity,
		})
	}

	pub(crate) fn coordination(&self) -> Coordination<'_> {
		let share = |communicator| {
			quest_sys::mpi::ThreadShared::new(communicator)
				.unwrap_or_else(|| abort_outside_step("MPI_THREAD_MULTIPLE is no longer provided"))
		};
		let (rank, ranks) = rank_count(&self.coordination);
		Coordination {
			agreements: share(&self.coordination),
			transport: share(&self.transport),
			rank,
			ranks,
		}
	}

	pub(crate) const fn counter(&self) -> &Cell<u64> {
		&self.steps
	}

	/// This rank's index. Known locally, so reading it cannot fail or hang.
	#[must_use]
	pub const fn rank(&self) -> i32 {
		self.rank
	}
	/// The communicator's size. Known locally, so reading it cannot fail or hang.
	#[must_use]
	pub const fn size(&self) -> i32 {
		self.size
	}
	/// The sequence number of the step that created this communicator, on its parent.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.identity
	}

	/// Run one collective step on this communicator. `Err` only ever means a
	/// rejection: this rank's own admission error, or `E::from(Rejection)` on its
	/// peers. Steps on a bare communicator and on every environment over it share
	/// one order.
	///
	/// # Errors
	/// A rejection.
	pub fn step<U, E>(
		&self,
		operation: Operation,
		touches: &[Sequence],
		admission: impl for<'s> FnOnce(&mut Step<'s, Self>) -> std::result::Result<Committed<'s, U>, E>,
	) -> std::result::Result<U, E>
	where
		E: From<Rejection> + Display,
	{
		super::run(
			&self.steps,
			self.coordination(),
			operation,
			touches,
			admission,
		)
	}

	/// Count all participating ranks sharing this node before independent
	/// groups split. Even ranks excluded from the driver join this step.
	pub(crate) fn node_participants(&self, included: bool) -> Result<usize> {
		self.step(Operation::NodeParticipants, &[], |step| {
			step.commit((), |(), _| {
				let node = fatal_errors(self.coordination.split_shared(self.rank))?;
				let mut count = 0_i32;
				node.all_reduce_into(&i32::from(included), &mut count, SystemOperation::sum());
				usize::try_from(count).map_err(|_| Error::Overflow)
			})
		})
	}

	/// Discover actual shared-memory placement using `MPI_COMM_TYPE_SHARED`.
	///
	/// # Errors
	/// A processor name that is not valid UTF-8 on any rank rejects on every rank.
	pub fn shared_memory_topology(&self) -> Result<SharedMemoryTopology> {
		self.step(Operation::SharedMemoryTopology, &[], |step| {
			let processor_name = ::mpi::environment::processor_name()
				.map_err(|_| Error::Value("MPI processor name is not valid UTF-8"))?;
			step.commit(processor_name, |processor_name, _| {
				let shared = fatal_errors(self.coordination.split_shared(self.rank))?;
				let mut leader_rank = self.rank;
				shared.process_at_rank(0).broadcast_into(&mut leader_rank);
				Ok(SharedMemoryTopology {
					leader_rank,
					local_rank: shared.rank(),
					local_size: shared.size(),
					processor_name,
				})
			})
		})
	}

	/// Duplicate this communicator: a step on this parent. The child starts its own
	/// sequence counter at 0.
	///
	/// # Errors
	/// A rejection by another rank.
	pub fn duplicate(&self) -> Result<Self> {
		self.step(Operation::Duplicate, &[], |step| {
			step.commit((), |(), effect| {
				Self::from_source(
					self.runtime,
					&self.quest,
					effect.sequence(),
					self.application.is_some(),
				)
			})
		})
	}

	/// Split by nonnegative color and key: a step on this parent. `None` excludes
	/// this rank. Each child starts its own sequence counter at 0.
	///
	/// # Errors
	/// A negative color on any rank rejects on every rank.
	pub fn split(&self, color: Option<i32>, key: i32) -> Result<Option<Self>> {
		self.step(Operation::Split, &[], |step| {
			if color.is_some_and(|color| color < 0) {
				return Err(Error::Value(
					"MPI split color must be nonnegative or excluded",
				));
			}
			step.commit(color, |color, effect| {
				self.split_admitted(color, key, effect.sequence())
			})
		})
	}

	fn split_admitted(
		&self,
		color: Option<i32>,
		key: i32,
		identity: Sequence,
	) -> Result<Option<Self>> {
		let color = color.map_or_else(Color::undefined, Color::with_value);
		self.quest
			.split_by_color_with_key(color, key)
			.map(|source| {
				Self::from_source(self.runtime, &source, identity, self.application.is_some())
			})
			.transpose()
	}

	/// Split consecutive rank groups of equal power-of-two size: a step on this parent.
	///
	/// # Errors
	/// A subgroup size that differs between ranks, is not a positive power of two,
	/// or does not divide the communicator size rejects on every rank.
	pub fn split_power_of_two(&self, subgroup_size: i32) -> Result<Self> {
		self.step(Operation::SplitPowerOfTwo, &[], |step| {
			step.require_equal(&subgroup_size.to_le_bytes());
			if subgroup_size <= 0 || subgroup_size.count_ones() != 1 {
				return Err(Error::Value(
					"subgroup size must be a positive power of two on every rank",
				));
			}
			if self.size.checked_rem(subgroup_size) != Some(0) {
				return Err(Error::Value("subgroup size must divide communicator size"));
			}
			let color = self
				.rank
				.checked_div(subgroup_size)
				.ok_or(Error::Overflow)?;
			step.commit(color, |color, effect| {
				self.split_admitted(Some(color), self.rank, effect.sequence())?
					.ok_or(Error::Value("a subgroup rank was excluded"))
			})
		})
	}

	/// A view for application messages, on a context of its own.
	#[must_use]
	pub fn threaded(&self) -> MpiThreadView<'_> {
		MpiThreadView::new(
			quest_sys::mpi::ThreadShared::new(self.application.as_ref().unwrap_or_else(|| {
				abort_outside_step("application messages are unavailable inside a distributed job")
			}))
			.unwrap_or_else(|| abort_outside_step("MPI_THREAD_MULTIPLE is no longer provided")),
		)
	}
}

/// Dropping a communicator is a teardown step, so a rank that drops it while its
/// peers open another step on it meets a handshake mismatch and the job aborts.
impl Drop for MpiCommunicator<'_> {
	fn drop(&mut self) {
		let teardown: Result<()> = self.step(Operation::DropCommunicator, &[], |step| {
			step.commit((), |(), _| Ok(()))
		});
		if let Err(error) = teardown {
			abort_outside_step(format!("communicator teardown was rejected: {error}"));
		}
		match self.runtime.communicators.get().checked_sub(1) {
			Some(remaining) => self.runtime.communicators.set(remaining),
			None => abort_outside_step("the runtime's communicator count is corrupt"),
		}
	}
}
