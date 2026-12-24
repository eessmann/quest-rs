//! Builder for a collective environment over a borrowed MPI communicator.
use super::CollectiveEnvironment;
use crate::collective::{NodePlacement, Operation, mpi::MpiCommunicator};
use crate::{Error, MemoryBudget, Result, environment::RuntimeResources, error::BackendResult};

/// Builder for a collective environment over a borrowed communicator.
/// Native GPU acceleration and native multithreading default to disabled.
pub struct CollectiveEnvironmentBuilder<'comm, 'runtime> {
	communicator: &'comm MpiCommunicator<'runtime>,
	budget: MemoryBudget,
	gpu: bool,
	threads: bool,
	placement: NodePlacement,
}
impl<'comm, 'runtime> CollectiveEnvironmentBuilder<'comm, 'runtime> {
	pub(super) const fn new(communicator: &'comm MpiCommunicator<'runtime>) -> Self {
		Self {
			communicator,
			budget: MemoryBudget::new(usize::MAX),
			gpu: false,
			threads: false,
			placement: NodePlacement {
				ranks_per_node: usize::MAX,
				node_budget: MemoryBudget::new(usize::MAX),
			},
		}
	}
	#[must_use]
	pub const fn memory_budget(mut self, budget: MemoryBudget) -> Self {
		self.budget = budget;
		self
	}
	#[must_use]
	pub const fn with_gpu_acceleration(mut self) -> Self {
		self.gpu = true;
		self
	}
	#[must_use]
	pub const fn with_multithreading(mut self) -> Self {
		self.threads = true;
		self
	}
	#[must_use]
	pub const fn node_placement(mut self, placement: NodePlacement) -> Self {
		self.placement = placement;
		self
	}
	/// Initialize `QuEST` over the communicator: an ordinary collective step.
	///
	/// Its common input is the GPU and threading configuration. Its local admission
	/// is the communicator size, the node placement and whether `QuEST` may still be
	/// initialized on this rank. Its native effect initializes `QuEST` and reads the
	/// environment snapshot.
	///
	/// # Errors
	/// A rejection: a configuration that differs between ranks, a size that is not a
	/// power of two, or a previous initialization on any rank.
	pub fn build(self) -> Result<CollectiveEnvironment<'comm, 'runtime>> {
		let Self {
			communicator,
			budget,
			gpu,
			threads,
			placement,
		} = self;
		communicator.step(Operation::BuildEnvironment, &[], |step| {
			step.require_equal(&[u8::from(gpu), u8::from(threads)]);
			for word in [placement.ranks_per_node, placement.node_budget.bytes()] {
				step.require_equal(&u64::try_from(word).unwrap_or(u64::MAX).to_le_bytes());
			}
			if step.ranks() == 0 || !step.ranks().is_power_of_two() {
				return Err(Error::Value(
					"QuEST communicator size must be a power of two",
				));
			}
			if placement.ranks_per_node == 0 {
				return Err(Error::Value(
					"node placement needs at least one rank per node",
				));
			}
			if !quest_sys::mpi::quest_can_initialize() {
				return Err(Error::Value(
					"QuEST initialization may only be attempted once on every rank",
				));
			}
			step.commit((), |(), effect| {
				quest_sys::mpi::init_quest(&communicator.quest, gpu, threads)
					.context("initializing collective environment")?;
				let snapshot =
					quest_sys::get_quest_env().context("reading collective environment")?;
				Ok(CollectiveEnvironment {
					resources: RuntimeResources::new_collective(snapshot, budget),
					communicator,
					placement,
					identity: effect.sequence(),
				})
			})
		})
	}
}
