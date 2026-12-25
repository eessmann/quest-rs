//! Native MPI FFI: the cxx bridge and every `unsafe` MPI call, exported as safe
//! functions over rsmpi handles.
//!
//! rsmpi's ABI is checked against the installed `QuEST::QuEST` target before any
//! runtime starts. The MPI owners, and the collective step that coordinates them,
//! live in `quest::collective`; this module holds no protocol and no owner.

use ::mpi as rsmpi;
use rsmpi::{topology::SimpleCommunicator, traits::AsRaw};

use crate::{QuestError, QuestResult, map_quest_result};

#[cxx::bridge(namespace = "quest_sys")]
mod ffi {
	unsafe extern "C++" {
		include!("quest_mpi.hpp");
		fn mpi_available() -> bool;
		fn mpi_quest_can_initialize() -> bool;
		fn mpi_validate_rsmpi_abi(
			layout: &[usize],
			version: u32,
			subversion: u32,
			multiple: i32,
			library: &str,
		) -> Result<()>;
		fn mpi_init_quest(
			communicator: i64,
			rank: i32,
			size: i32,
			gpu: bool,
			threads: bool,
		) -> Result<()>;
		fn mpi_drop_quest() -> Result<()>;
		fn mpi_quest_is_quiescent() -> bool;
		fn mpi_abort_job();
	}
}

/// Whether the installed `QuEST` was built with MPI and subcommunicators.
#[must_use]
pub fn mpi_available() -> bool {
	ffi::mpi_available()
}

/// End every rank with `MPI_Abort` on `MPI_COMM_WORLD`, or the process when MPI is
/// not live. This logs nothing: its caller logs one line first. Never unwinds.
pub fn abort_job() -> ! {
	ffi::mpi_abort_job();
	std::process::abort()
}

/// Whether `QuEST` has never been initialized in this process, on this rank.
#[must_use]
pub fn quest_can_initialize() -> bool {
	ffi::mpi_quest_can_initialize()
}

/// Whether no distributed `QuEST` environment is live on this rank.
#[must_use]
pub fn quest_is_quiescent() -> bool {
	ffi::mpi_quest_is_quiescent()
}

/// Install MPI's builtin fatal error handler on a live communicator.
///
/// rsmpi ignores most MPI result codes, so `MPI_ERRORS_RETURN` is unsafe as a
/// recovery policy for every operation and destructor the MPI owners expose.
///
/// # Errors
/// Returns an error if MPI refuses the handler.
pub fn set_fatal_errors(communicator: &SimpleCommunicator) -> QuestResult<()> {
	// SAFETY: the communicator is live, owned by rsmpi, and the runtime has been
	// initialized. This only installs MPI's builtin fatal handler; ownership is
	// unchanged.
	let status = unsafe {
		rsmpi::ffi::MPI_Comm_set_errhandler(
			communicator.as_raw(),
			rsmpi::ffi::RSMPI_ERRORS_ARE_FATAL,
		)
	};
	if u32::try_from(status) != Ok(rsmpi::ffi::MPI_SUCCESS) {
		return Err(QuestError::Lifecycle(
			"MPI refused the fatal error handler".into(),
		));
	}
	Ok(())
}

/// Hand a live communicator to `QuEST` and initialize its distributed environment.
///
/// The communicator stays owned by rsmpi; `QuEST` receives its Fortran handle.
///
/// # Errors
/// Returns `QuEST`'s rejection of the communicator or configuration.
pub fn init_quest(communicator: &SimpleCommunicator, gpu: bool, threads: bool) -> QuestResult<()> {
	use rsmpi::traits::Communicator as _;
	// SAFETY: this live rsmpi communicator outlives the native environment, which
	// its caller drops first. Conversion only creates a Fortran representation,
	// never transfers ownership. Build/runtime ABI checks precede this handoff.
	let handle = unsafe { rsmpi::ffi::RSMPI_Comm_c2f(communicator.as_raw()) };
	map_quest_result(ffi::mpi_init_quest(
		i64::from(handle),
		communicator.rank(),
		communicator.size(),
		gpu,
		threads,
	))
}

/// Finalize the distributed `QuEST` environment.
///
/// # Errors
/// Returns `QuEST`'s rejection, for example while a native resource is still live.
pub fn drop_quest() -> QuestResult<()> {
	map_quest_result(ffi::mpi_drop_quest())
}

/// A borrowed communicator that may be shared across threads, because the runtime
/// provides `MPI_THREAD_MULTIPLE`.
#[derive(Clone, Copy)]
pub struct ThreadShared<'communicator>(&'communicator SimpleCommunicator);

// SAFETY: `ThreadShared::new` only succeeds under MPI_THREAD_MULTIPLE, which permits
// concurrent MPI calls from any thread. The borrow keeps the communicator alive and
// exposes it immutably, so no thread can free it while another uses it.
unsafe impl Send for ThreadShared<'_> {}
// SAFETY: as for `Send`; MPI_THREAD_MULTIPLE permits concurrent calls on one
// communicator. Message matching and order remain the caller's protocol.
unsafe impl Sync for ThreadShared<'_> {}

impl<'communicator> ThreadShared<'communicator> {
	/// Share a communicator across threads, if the live runtime provides
	/// `MPI_THREAD_MULTIPLE`.
	#[must_use]
	pub fn new(communicator: &'communicator SimpleCommunicator) -> Option<Self> {
		(rsmpi::environment::threading_support() == rsmpi::environment::Threading::Multiple)
			.then_some(Self(communicator))
	}
	#[must_use]
	pub const fn communicator(self) -> &'communicator SimpleCommunicator {
		self.0
	}
}

const fn rsmpi_layout() -> [usize; 11] {
	[
		size_of::<rsmpi::ffi::MPI_Comm>(),
		align_of::<rsmpi::ffi::MPI_Comm>(),
		size_of::<rsmpi::ffi::RSMPI_Fint>(),
		align_of::<rsmpi::ffi::RSMPI_Fint>(),
		size_of::<rsmpi::ffi::MPI_Status>(),
		align_of::<rsmpi::ffi::MPI_Status>(),
		std::mem::offset_of!(rsmpi::ffi::MPI_Status, MPI_SOURCE),
		std::mem::offset_of!(rsmpi::ffi::MPI_Status, MPI_TAG),
		std::mem::offset_of!(rsmpi::ffi::MPI_Status, MPI_ERROR),
		size_of::<rsmpi::ffi::MPI_Request>(),
		align_of::<rsmpi::ffi::MPI_Request>(),
	]
}

/// Check rsmpi's generated MPI ABI against `QuEST`'s MPI, before `MPI_Init`.
///
/// # Errors
/// Returns an error when the generated layout, version or library differs.
pub fn validate_rsmpi_abi() -> QuestResult<()> {
	validate_rsmpi_layout(&rsmpi_layout())
}

fn validate_rsmpi_layout(layout: &[usize]) -> QuestResult<()> {
	// SAFETY: this immutable constant is supplied by mpi-sys's compiled C shim
	// and is readable before MPI initialization. Comparing generated layouts and
	// constants also catches stale bindgen artifacts from an earlier MPICC.
	let multiple = unsafe { rsmpi::ffi::RSMPI_THREAD_MULTIPLE };
	map_quest_result(ffi::mpi_validate_rsmpi_abi(
		layout,
		rsmpi::ffi::MPI_VERSION,
		rsmpi::ffi::MPI_SUBVERSION,
		multiple,
		env!("QUEST_RSMPI_LIBRARY"),
	))
}

#[cfg(test)]
mod generated_abi_tests {
	use super::*;
	fn invalid(message: &str) -> QuestError {
		QuestError::InvalidInput(message.into())
	}
	#[test]
	fn request_size_and_alignment_mismatches_are_rejected_before_initialization() -> QuestResult<()>
	{
		let layout = rsmpi_layout();
		validate_rsmpi_layout(&layout)?;
		for slot in [9, 10] {
			let mut mismatch = layout;
			let value = mismatch
				.get_mut(slot)
				.ok_or_else(|| invalid("request layout slot"))?;
			*value = value
				.checked_add(1)
				.ok_or_else(|| invalid("layout overflow"))?;
			match validate_rsmpi_layout(&mismatch) {
				Err(error) if error.to_string().contains("generated MPI ABI differs") => {}
				_ => return Err(invalid("MPI_Request layout mismatch was not rejected")),
			}
		}
		Ok(())
	}

	#[test]
	fn same_size_alignment_override_is_rejected_before_initialization() -> QuestResult<()> {
		validate_rsmpi_abi()?;
		let mut layout = rsmpi_layout();
		let alignment = layout
			.get_mut(5)
			.ok_or_else(|| invalid("status alignment slot"))?;
		*alignment = alignment
			.checked_add(1)
			.ok_or_else(|| invalid("alignment overflow"))?;
		let rejected = validate_rsmpi_layout(&layout);
		match rejected {
			Err(error) if error.to_string().contains("generated MPI ABI differs") => Ok(()),
			_ => Err(invalid("same-size MPI alignment mismatch was not rejected")),
		}
	}
}
