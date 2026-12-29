//! One driver on each rank of a distributed job. The runtime owns bootstrap,
//! the group and teardown. The driver receives only scoped handles.
#![cfg_attr(
	not(test),
	expect(dead_code, reason = "private until the coherent caller switch")
)]

mod owners;
mod preparation;
mod register;

use crate::execution::coherent::Prepared;
use crate::{
	DeploymentSnapshot, EnvironmentView, Error, MemoryBudget, Result,
	collective::{
		CollectiveEnvironment, ExecutionContext, MpiRuntime, NodePlacement, Operation, Sequence,
	},
};
use owners::Owners;
use std::{cell::Cell, marker::PhantomData};

/// Select the rank group before attaching `QuEST`.
#[derive(Clone, Copy)]
pub enum Placement<'a> {
	World,
	/// Consecutive groups of the same power-of-two size.
	Groups {
		size: i32,
	},
	/// Map this world rank to a nonnegative group and an ordering key.
	/// Equal keys are ordered by world rank. None excludes the rank.
	ByRank(&'a dyn Fn(usize) -> Option<(i32, i32)>),
}

/// A rank may set its own limit. The node limit is common across the world.
/// Both are unbounded by default.
#[derive(Clone, Copy)]
pub struct Limits {
	pub rank: MemoryBudget,
	pub node: MemoryBudget,
}

impl Default for Limits {
	fn default() -> Self {
		Self {
			rank: MemoryBudget::new(usize::MAX),
			node: MemoryBudget::new(usize::MAX),
		}
	}
}

/// A scoped borrow of the environment. Its lifetime is invariant and its
/// environment stays on the thread that initialized MPI.
pub struct Job<'job> {
	environment: &'job CollectiveEnvironment<'job, 'job>,
	registers: Owners<'job, crate::Register<'job, crate::StateVector>>,
	plans: Owners<'job, Prepared<'job>>,
	world_rank: usize,
	world_ranks: usize,
	ranks_on_node: usize,
	_scope: PhantomData<Cell<&'job ()>>,
}

/// The job retains the native register. Dropping this handle is local.
pub struct StateVector<'driver, 'job> {
	job: &'driver Job<'job>,
	sequence: Sequence,
	deployment: DeploymentSnapshot,
}

/// A scoped handle to a closed plan. The job retains the owner until
/// collective release or shutdown, even if this handle is forgotten.
pub struct PreparedCoherentProgram<'driver, 'job> {
	job: &'driver Job<'job>,
	sequence: Sequence,
	report: crate::PreparationReport,
	profiles: usize,
}

impl Job<'_> {
	/// Invoke the writer on the group root only after all ranks have entered.
	/// A failed writer may have produced partial output. The root retains the
	/// original cause and peers receive a rejection before the driver resumes.
	/// Map writer failures explicitly with `map_err(Error::RootIo)`.
	///
	/// # Errors
	/// The writer's error on the root and a rejection on peers.
	pub fn report_on_root(&self, write: impl FnOnce() -> Result<()>) -> Result<()> {
		self.environment.step(Operation::ReportOnRoot, &[], |step| {
			step.agree(Ok::<_, Error>(()))?;
			if step.rank() == 0 {
				write()?;
			} else {
				// Captured destructors are user code too. Run them while
				// the step still forbids callback reentry.
				drop(write);
			}
			step.commit((), |(), _| Ok(()))
		})
	}

	pub fn rank(&self) -> usize {
		self.environment.communicator().coordination().rank()
	}

	pub fn ranks(&self) -> usize {
		self.environment.communicator().coordination().ranks()
	}

	pub const fn world_rank(&self) -> usize {
		self.world_rank
	}

	pub const fn world_ranks(&self) -> usize {
		self.world_ranks
	}

	/// Participating ranks sharing this node across every group.
	pub const fn ranks_on_node(&self) -> usize {
		self.ranks_on_node
	}

	pub const fn view(&self) -> EnvironmentView<'_> {
		self.environment.view()
	}
}

/// Every world rank calls once. Excluded ranks complete world setup and
/// teardown, skip `QuEST` and the driver and return `Ok(None)`.
///
/// # Errors
/// Initialization, group selection or the driver can fail. Every rank in
/// a participating group agrees on the driver outcome before teardown.
pub fn run<T>(
	placement: Placement<'_>,
	limits: Limits,
	driver: impl for<'job> FnOnce(&Job<'job>) -> Result<T>,
) -> Result<Option<T>> {
	let runtime = MpiRuntime::initialize()?;
	let world = runtime.open_world(false)?;
	let world_rank = world.coordination().rank();
	let world_ranks = world.coordination().ranks();
	let (assignment, ranks_on_node, ranks_per_node, rank_budget) =
		world.step(Operation::SelectGroup, &[], |step| {
			let (mode, assignment) = match placement {
				Placement::World => (0, None),
				Placement::Groups { .. } => (1, None),
				Placement::ByRank(assign) => (2, assign(world_rank)),
			};
			step.require_equal(&[mode]);
			step.require_equal(&limits.node.bytes().to_le_bytes());
			let included = !matches!(placement, Placement::ByRank(_)) || assignment.is_some();
			let ranks_on_node = step.exchange(|lane| lane.node_participants(included))?;
			let maximum = step.agree_max(ranks_on_node)?;
			// Several groups can share one node. Give each participating rank its
			// own share before splitting so later reservations stay group-local.
			let budget = if included && limits.node.bytes() != usize::MAX {
				let share = limits
					.node
					.bytes()
					.checked_div(ranks_on_node)
					.ok_or(Error::Overflow)?;
				MemoryBudget::new(share.min(limits.rank.bytes()))
			} else {
				limits.rank
			};
			let selection = (assignment, ranks_on_node, maximum, budget);
			step.commit(selection, |values, _| Ok::<_, Error>(values))
		})?;
	let group = match placement {
		Placement::World => world,
		Placement::Groups { size } => world.split_power_of_two(size)?,
		Placement::ByRank(_) => {
			let (color, key) = assignment.map_or((None, 0), |(group, key)| (Some(group), key));
			let Some(group) = world.split(color, key)? else {
				return Ok(None);
			};
			group
		}
	};
	let environment = CollectiveEnvironment::builder(&group)
		.memory_budget(rank_budget)
		.node_placement(NodePlacement {
			ranks_per_node,
			node_budget: limits.node,
		})
		.build()?;
	let job = Job {
		environment: &environment,
		registers: Owners::new(),
		plans: Owners::new(),
		world_rank,
		world_ranks,
		ranks_on_node,
		_scope: PhantomData,
	};
	let result = driver(&job);
	let outcome = environment.step(Operation::FinishJob, &[], |step| {
		step.commit(result?, |value, _| Ok(Some(value)))
	});
	// Every rank drains the same resources, even after a rejected driver result.
	loop {
		let register = job.registers.newest();
		let plan = job.plans.newest();
		match (register, plan) {
			(None, None) => break,
			(Some(seq), Some(other)) if seq > other => job.release_register(seq)?,
			(_, Some(seq)) => job.release_plan(seq)?,
			(Some(seq), None) => job.release_register(seq)?,
		}
	}
	outcome
}

#[cfg(test)]
mod tests;
