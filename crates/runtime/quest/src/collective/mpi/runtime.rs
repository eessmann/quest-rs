//! The MPI runtime owner, its panic hook, and its private coordination context.
use super::{Coordination, MpiCommunicator, rank_count, sealed::MpiScope};
use crate::collective::{Operation, Sequence, step};
use crate::{Error, Result};
use ::mpi::{
	collective::SystemOperation,
	environment::{Threading, Universe},
	topology::SimpleCommunicator,
	traits::{Communicator, CommunicatorCollectives},
};
use std::{
	cell::Cell,
	marker::PhantomData,
	panic::PanicHookInfo,
	rc::Rc,
	sync::{
		Mutex,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	thread::{self, ThreadId},
};

static INITIALIZATION_ATTEMPTED: Mutex<bool> = Mutex::new(false);
/// Whether the runtime is live: the panic hook aborts the job only then.
static LIVE: AtomicBool = AtomicBool::new(false);
static WORLD_RANK: AtomicUsize = AtomicUsize::new(0);

fn lifecycle(operation: &'static str, message: &str) -> Error {
	Error::Backend {
		operation,
		source: quest_sys::QuestError::Lifecycle(message.into()),
	}
}

/// Log one line and end the job outside any step.
pub fn abort_outside_step(cause: impl std::fmt::Display) -> ! {
	step::log_abort(WORLD_RANK.load(Ordering::Acquire), None, cause);
	quest_sys::mpi::abort_job()
}

fn panic_line(info: &PanicHookInfo<'_>) -> String {
	let payload = info
		.payload()
		.downcast_ref::<&str>()
		.copied()
		.or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
		.unwrap_or("non-string payload");
	let location = info
		.location()
		.map_or_else(String::new, |l| format!(" at {}:{}", l.file(), l.line()));
	format!("panic{location}: {}", payload.replace('\n', " "))
}

/// ADR-0003: any panic on any thread while the runtime is live aborts the job.
///
/// The hook runs before the panic runtime unwinds or aborts, so it also covers
/// `panic = "abort"` builds and destructors that run during unwinding.
fn install_panic_hook() {
	let previous = std::panic::take_hook();
	std::panic::set_hook(Box::new(move |info| {
		if LIVE.load(Ordering::Acquire) {
			step::log_abort(
				WORLD_RANK.load(Ordering::Acquire),
				step::innermost(),
				panic_line(info),
			);
			quest_sys::mpi::abort_job();
		}
		previous(info);
	}));
}

/// The runtime's private coordination context over `MPI_COMM_WORLD`, with its own
/// sequence counter. `world()` and the runtime's teardown are steps on it.
pub struct RuntimeContext {
	communicator: SimpleCommunicator,
	steps: Cell<u64>,
}
impl MpiScope for RuntimeContext {}
impl RuntimeContext {
	fn coordination(&self) -> Coordination<'_> {
		let shared = quest_sys::mpi::ThreadShared::new(&self.communicator)
			.unwrap_or_else(|| abort_outside_step("MPI_THREAD_MULTIPLE is no longer provided"));
		let (rank, ranks) = rank_count(&self.communicator);
		Coordination {
			agreements: shared,
			transport: shared,
			rank,
			ranks,
		}
	}
}

/// Admitted rsmpi universe with mandatory `MPI_THREAD_MULTIPLE` support.
///
/// An existing MPI runtime is rejected. Every owner stays on the initializing
/// thread, and the rsmpi universe drops after its borrowed communicators. Dropping
/// the runtime is a collective teardown step whose native effect is `MPI_Finalize`.
pub struct MpiRuntime {
	context: Option<RuntimeContext>,
	universe: Option<Universe>,
	owner: ThreadId,
	pub(super) communicators: Cell<usize>,
	_thread: PhantomData<Rc<()>>,
}

impl MpiRuntime {
	#[must_use]
	pub fn is_available() -> bool {
		quest_sys::mpi::mpi_available()
	}

	#[must_use]
	pub fn is_finalized() -> bool {
		let _admission = INITIALIZATION_ATTEMPTED
			.lock()
			.unwrap_or_else(|_| abort_outside_step("the MPI initialization lock is poisoned"));
		if let Err(error) = quest_sys::mpi::validate_rsmpi_abi() {
			abort_outside_step(format!("rsmpi's MPI ABI differs from QuEST's: {error}"));
		}
		::mpi::environment::is_finalized()
	}

	/// Initialize MPI with `MPI_THREAD_MULTIPLE` on every rank, and install the
	/// panic hook that aborts the job on any panic while the runtime is live.
	///
	/// # Errors
	/// Rejects a second attempt, an ABI mismatch, or a rank without
	/// `MPI_THREAD_MULTIPLE` (on every rank).
	pub fn initialize() -> Result<Self> {
		// An ordinary second launch is a lifecycle error. Reentry while a peer
		// is inside a step is divergence, like opening any other nested step.
		if LIVE.load(Ordering::Acquire)
			&& let Some(active) = step::innermost()
		{
			step::log_abort(
				WORLD_RANK.load(Ordering::Acquire),
				Some(active),
				"job reentry",
			);
			quest_sys::mpi::abort_job();
		}
		let mut attempted = INITIALIZATION_ATTEMPTED
			.lock()
			.unwrap_or_else(|_| abort_outside_step("the MPI initialization lock is poisoned"));
		quest_sys::mpi::validate_rsmpi_abi().map_err(|source| Error::Backend {
			operation: "checking rsmpi's MPI ABI",
			source,
		})?;
		if *attempted || ::mpi::environment::is_initialized() || ::mpi::environment::is_finalized()
		{
			return Err(lifecycle(
				"initializing MPI",
				"MPI initialization requires an unattempted, uninitialized runtime",
			));
		}
		*attempted = true;
		let (universe, provided) = ::mpi::initialize_with_threading(Threading::Multiple)
			.ok_or_else(|| lifecycle("initializing MPI", "rsmpi rejected MPI initialization"))?;
		let world = universe.world();
		WORLD_RANK.store(
			usize::try_from(world.rank()).unwrap_or(0),
			Ordering::Release,
		);
		install_panic_hook();
		LIVE.store(true, Ordering::Release);
		for communicator in [&world, &SimpleCommunicator::self_comm()] {
			if let Err(error) = quest_sys::mpi::set_fatal_errors(communicator) {
				abort_outside_step(error);
			}
		}
		// The one hand-written agreement left: it runs before any communicator exists.
		let mut all_multiple = 0;
		world.all_reduce_into(
			&i32::from(provided == Threading::Multiple),
			&mut all_multiple,
			SystemOperation::min(),
		);
		if all_multiple == 0 {
			LIVE.store(false, Ordering::Release);
			drop(universe);
			return Err(lifecycle(
				"initializing MPI",
				"MPI_THREAD_MULTIPLE was requested but not provided on every rank",
			));
		}
		let context = world.duplicate();
		if let Err(error) = quest_sys::mpi::set_fatal_errors(&context) {
			abort_outside_step(error);
		}
		let runtime = Self {
			context: Some(RuntimeContext {
				communicator: context,
				steps: Cell::new(0),
			}),
			universe: Some(universe),
			owner: thread::current().id(),
			communicators: Cell::new(0),
			_thread: PhantomData,
		};
		// Keep admission serialized through init/support checks and possible
		// failed-admission finalization, not merely the attempted flag update.
		drop(attempted);
		Ok(runtime)
	}

	/// # Errors
	/// Rejects a call from a thread other than the initializing thread.
	pub fn is_active(&self) -> Result<bool> {
		if self.owner != thread::current().id() {
			return Err(lifecycle(
				"reading the MPI runtime state",
				"MPI ownership operation requires initializing thread",
			));
		}
		Ok(!::mpi::environment::is_finalized())
	}

	#[must_use]
	pub fn thread_multiple(&self) -> bool {
		::mpi::environment::threading_support() == Threading::Multiple
	}

	fn context(&self) -> &RuntimeContext {
		self.context
			.as_ref()
			.unwrap_or_else(|| abort_outside_step("the MPI runtime's coordination context is gone"))
	}

	/// Create a communicator over every rank: a step on the runtime's own context.
	///
	/// # Errors
	/// A rejection by another rank.
	pub fn world(&self) -> Result<MpiCommunicator<'_>> {
		self.open_world(true)
	}

	pub(crate) fn open_world(&self, application_messages: bool) -> Result<MpiCommunicator<'_>> {
		let context = self.context();
		super::run(
			&context.steps,
			context.coordination(),
			// The number of MPI contexts differs. Detect mixed entry before
			// any rank can start duplicating the world.
			if application_messages {
				Operation::World
			} else {
				Operation::OpenJob
			},
			&[],
			|step: &mut crate::collective::Step<'_, RuntimeContext>| {
				let universe = self.universe.as_ref().ok_or_else(|| {
					lifecycle("creating the world communicator", "MPI is finalized")
				})?;
				step.commit(universe, |universe, effect| {
					MpiCommunicator::from_source(
						self,
						&universe.world(),
						effect.sequence(),
						application_messages,
					)
				})
			},
		)
	}
}

impl Drop for MpiRuntime {
	fn drop(&mut self) {
		let _admission = INITIALIZATION_ATTEMPTED
			.lock()
			.unwrap_or_else(|_| abort_outside_step("the MPI initialization lock is poisoned"));
		let Some(context) = self.context.take() else {
			return;
		};
		let communicators = self.communicators.get();
		let universe = &mut self.universe;
		let teardown: Result<()> = super::run(
			&context.steps,
			context.coordination(),
			Operation::DropRuntime,
			&[],
			|step: &mut crate::collective::Step<'_, RuntimeContext>| {
				if communicators != 0 {
					return Err(lifecycle(
						"dropping the MPI runtime",
						"a communicator is still live on this rank",
					));
				}
				if !quest_sys::mpi::quest_is_quiescent() {
					return Err(lifecycle(
						"dropping the MPI runtime",
						"a QuEST environment is still live on this rank",
					));
				}
				step.commit((), |(), _| Ok(()))
			},
		);
		if let Err(error) = teardown {
			step::abort_job(
				crate::collective::Transport::Mpi(context.coordination()),
				Operation::DropRuntime,
				Sequence(context.steps.get().saturating_sub(1)),
				format!("teardown rejected: {error}"),
			);
		}
		drop(context);
		LIVE.store(false, Ordering::Release);
		drop(universe.take());
		if !::mpi::environment::is_finalized() {
			abort_outside_step("MPI_Finalize did not finalize the runtime");
		}
	}
}
