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
use super::{
	Committed, ExecutionContext, NodePlacement, Operation, Rejection, Sequence, Step,
	context::sealed::{Native, NativeRegister},
	mpi::{MpiCommunicator, MpiThreadView, sealed::MpiScope},
};
use crate::{
	Complex64, EnvironmentView, Error, Executable, MemoryBudget, Outcome, Probability, Program,
	QubitCount, Register, Result, RunOutput, StateVector,
	dispatch_recipe::GateRecipeLibrary,
	environment::{Reservation, RuntimeResources},
	error::BackendResult,
	preparation::RegisterShape,
	values::reserve_vec,
};
use std::fmt::Display;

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
	communicator: &'comm MpiCommunicator<'runtime>,
	placement: NodePlacement,
	identity: Sequence,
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
impl<'r> NativeRegister<'r> for CollectiveRegister<'r, '_, '_> {
	fn native(&mut self) -> &mut Register<'r, StateVector> {
		&mut self.inner
	}
	fn shape(&self) -> RegisterShape<'r> {
		RegisterShape::of(&self.inner)
	}
	fn deployment(&self) -> crate::RegisterDeployment {
		self.inner.deployment()
	}
	fn identity(&self) -> Option<Sequence> {
		Some(self.id)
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
		CollectiveEnvironmentBuilder {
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

	fn prepare_coherent_using(
		&self,
		program: Program<Executable>,
		library: Option<&mut GateRecipeLibrary>,
	) -> Result<PreparedCoherentProgram<'_, 'comm, 'runtime>> {
		self.step(Operation::Prepare, &[], |step| {
			let output_bytes = crate::output_storage::estimated_bytes(program.ssa())?;
			let program_bytes = program
				.resources()
				.ir_bytes
				.checked_add(program.resources().source_bytes)
				.and_then(|n| n.checked_add(output_bytes))
				.ok_or(Error::Overflow)?;
			let program_storage = self.resources.reserve(program_bytes)?;
			let remaining = self
				.resources
				.memory_budget()
				.bytes()
				.saturating_sub(self.resources.allocated_bytes());
			// Reserve all simultaneous scratch before either VM replay. Region storage
			// includes its bind/plan copies; both encoders enforce their own slice.
			let slice = remaining / 4;
			let vm_storage = self.resources.reserve(slice)?;
			let region_storage = self.resources.reserve(slice)?;
			let payload_storage = self.resources.reserve(slice)?;
			let output_storage = self.resources.reserve(slice)?;
			let limits = crate::InterpreterLimits {
				storage_bytes: slice.min(crate::InterpreterLimits::default().storage_bytes),
				..crate::InterpreterLimits::default()
			};
			let plan = program
				.try_coherent_region_with_limits(limits, crate::ProgramLimits::default(), slice)?
				.plan()?;
			super::admission::admit(&plan, step.ranks(), slice)?;
			let output = coherent_output(&program, limits)?;
			super::payload::require_equal(step, |sink| super::payload::encode(&plan, slice, sink))?;
			step.require_equal(&crate::output_storage::encode(&output, slice)?);
			drop(output_storage);
			drop(payload_storage);
			drop(vm_storage);
			// Every rank admits over one agreed fingerprint.
			let inputs = self.resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			let admission = self
				.resources
				.admit_plan_with_library(plan, &inputs, library)?;
			let mut report = admission.preparation_report();
			report.retained_bytes = report
				.retained_bytes
				.checked_add(program_bytes)
				.ok_or(Error::Overflow)?;
			super::admission::agree_matrix_pairs(step, &admission);
			step.commit(admission, |admission, effect| {
				let inner = admission.materialize()?;
				drop(region_storage);
				Ok(PreparedCoherentProgram {
					inner,
					program,
					output,
					output_bytes,
					report,
					_program_storage: program_storage,
					environment: self,
					id: effect.sequence(),
				})
			})
		})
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

/// A distributed state vector; every public operation is a collective step.
pub struct CollectiveRegister<'env, 'comm, 'runtime> {
	pub(crate) inner: Register<'env, StateVector>,
	pub(crate) environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	pub(crate) id: Sequence,
}
impl CollectiveRegister<'_, '_, '_> {
	/// The sequence number of the step that allocated this register.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
	/// Replace a bounded slice of this rank's CPU partition. The caller supplies
	/// local amplitudes only; no complete-state broadcast or gather occurs.
	/// # Errors
	/// A rejection: nonfinite values, invalid local ranges, GPU execution or budgets.
	pub fn write_local_amplitudes(&mut self, start: usize, values: &[Complex64]) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::WriteLocalAmplitudes, &[self.id], |step| {
			if self.deployment().is_gpu_accelerated()
				|| start
					.checked_add(values.len())
					.is_none_or(|end| end > self.deployment().local_amplitudes())
				|| values
					.iter()
					.any(|value| !value.re.is_finite() || !value.im.is_finite())
			{
				return Err(Error::Value("invalid local amplitude slice"));
			}
			let reservation = environment
				.resources
				.reserve(crate::values::bytes_for(values.len(), 1)?)?;
			let values = crate::register::pack(values.iter().copied(), values.len())?;
			let start = i64::try_from(start).map_err(|_| Error::Overflow)?;
			step.commit(
				(reservation, values, start),
				|(_reservation, values, start), _| {
					quest_sys::write_local_qureg_amps(self.inner.pin(), start, &values)
						.context("writing collective local partition")
				},
			)
		})
	}
	/// Read a bounded CPU partition slice, without complete-state replication.
	/// # Errors
	/// A rejection: invalid local ranges, GPU execution or budgets.
	pub fn read_local_amplitudes(&self, start: usize, count: usize) -> Result<Vec<Complex64>> {
		self.environment
			.step(Operation::ReadLocalAmplitudes, &[self.id], |step| {
				if self.deployment().is_gpu_accelerated()
					|| start
						.checked_add(count)
						.is_none_or(|end| end > self.deployment().local_amplitudes())
				{
					return Err(Error::Value("invalid local amplitude slice"));
				}
				let reservation = self
					.environment
					.resources
					.reserve(crate::values::bytes_for(count, 2)?)?;
				let mut values = reserve_vec(count)?;
				values.resize(count, quest_sys::QuestComplex { re: 0.0, im: 0.0 });
				let start = i64::try_from(start).map_err(|_| Error::Overflow)?;
				step.commit(
					(reservation, values, start),
					|(_reservation, mut values, start), _| {
						quest_sys::read_local_qureg_amps(&self.inner.native, start, &mut values)
							.context("reading collective local partition")?;
						Ok(values
							.into_iter()
							.map(|value| Complex64::new(value.re, value.im))
							.collect())
					},
				)
			})
	}
	/// Actual native deployment of this register on the calling rank.
	#[must_use]
	pub const fn deployment(&self) -> crate::RegisterDeployment {
		self.inner.deployment()
	}
	#[must_use]
	pub const fn environment(&self) -> EnvironmentView<'_> {
		self.environment.view()
	}
	/// Borrow the collective owner without extending its communicator/runtime
	/// lifetime. Collective operations must retain the same ordering on all ranks.
	#[must_use]
	pub const fn collective_environment(&self) -> &CollectiveEnvironment<'_, '_> {
		self.environment
	}
	#[must_use]
	pub const fn num_qubits(&self) -> QubitCount {
		self.inner.num_qubits()
	}
	/// # Errors
	/// A rejection by another rank.
	pub fn init_zero(&mut self) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::InitZero, &[self.id], |step| {
			step.commit((), |(), _| self.inner.init_zero())
		})
	}
	/// # Errors
	/// A rejection by another rank.
	pub fn init_plus(&mut self) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::InitPlus, &[self.id], |step| {
			step.commit((), |(), _| self.inner.init_plus())
		})
	}
	/// Initialize from amplitudes supplied only by `root`.
	///
	/// Three complete-state host buffers coexist on every rank: broadcast bytes,
	/// Rust bridge values, and the C++ complex conversion. Their common reservation
	/// is bounded by every rank's budget and released after native initialization.
	/// # Errors
	/// A rejection: an invalid root, non-root input, bad length, nonfinite values, or
	/// any rank's budget failure.
	pub fn init_pure_from_root(
		&mut self,
		root: i32,
		amplitudes: Option<&[Complex64]>,
	) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::InitPureFromRoot, &[self.id], |step| {
			step.require_equal(&root.to_le_bytes());
			let count = self.inner.dimension();
			if usize::try_from(root).map_or(true, |root| root >= step.ranks()) {
				return Err(Error::Value("invalid collective input root"));
			}
			if usize::try_from(root).ok() == Some(step.rank()) {
				let values = amplitudes.ok_or(Error::Value("root amplitudes are required"))?;
				if values.len() != count
					|| values
						.iter()
						.any(|x| !x.re.is_finite() || !x.im.is_finite())
				{
					return Err(Error::Value(
						"root amplitudes have invalid length or nonfinite entries",
					));
				}
			} else if amplitudes.is_some() {
				return Err(Error::Value("only the root supplies amplitudes"));
			}
			let bytes = count.checked_mul(16).ok_or(Error::Overflow)?;
			let storage = environment
				.resources
				.reserve(bytes.checked_mul(3).ok_or(Error::Overflow)?)?;
			let mut wire = reserve_vec(bytes)?;
			wire.resize(bytes, 0);
			let mut native = reserve_vec(count)?;
			if let Some(values) = amplitudes {
				for (value, slot) in values.iter().zip(wire.as_chunks_mut::<16>().0.iter_mut()) {
					let (re, im) = slot.split_at_mut(8);
					re.copy_from_slice(&value.re.to_bits().to_le_bytes());
					im.copy_from_slice(&value.im.to_bits().to_le_bytes());
				}
			}
			native.resize(count, quest_sys::QuestComplex { re: 0., im: 0. });
			step.commit(
				(storage, wire, native),
				|(_storage, mut wire, mut native), effect| {
					let mut lane = effect.lane();
					for chunk in wire.chunks_mut(8192) {
						lane.broadcast_bytes(root, chunk);
					}
					for (slot, value) in native.iter_mut().zip(wire.as_chunks::<16>().0.iter()) {
						let (re, im) = value.split_at(8);
						let word = |bytes: &[u8]| {
							let mut word = [0_u8; 8];
							word.copy_from_slice(bytes);
							f64::from_bits(u64::from_le_bytes(word))
						};
						*slot = quest_sys::QuestComplex {
							re: word(re),
							im: word(im),
						};
					}
					quest_sys::init_arbitrary_pure_state(self.inner.pin(), &native)
						.context("initializing collective pure state")
				},
			)
		})
	}
	/// # Errors
	/// A rejection by another rank.
	pub fn total_probability(&self) -> Result<f64> {
		self.environment
			.step(Operation::TotalProbability, &[self.id], |step| {
				step.commit((), |(), _| self.inner.total_probability())
			})
	}
	/// # Errors
	/// A rejection: mismatched or invalid qubit/outcome arguments.
	pub fn probability(&self, qubit: usize, outcome: Outcome) -> Result<Probability> {
		self.environment
			.step(Operation::Probability, &[self.id], |step| {
				step.require_equal(&qubit_outcome(qubit, outcome));
				self.inner.check_qubit(qubit)?;
				step.commit((), |(), _| self.inner.probability(qubit, outcome))
			})
	}
	/// Apply an unnormalized one-qubit projector collectively; norm squared is
	/// available through `total_probability` for postselection accounting.
	/// # Errors
	/// A rejection: mismatched or invalid qubit/outcome arguments.
	pub fn project(&mut self, qubit: usize, outcome: Outcome) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::Project, &[self.id], |step| {
			step.require_equal(&qubit_outcome(qubit, outcome));
			let qubit = self.inner.check_qubit(qubit)?;
			step.commit(qubit, |qubit, _| {
				quest_sys::apply_qubit_projector(
					self.inner.pin(),
					qubit,
					i32::from(outcome.as_bool()),
				)
				.context("projecting collective register")
			})
		})
	}
}

fn qubit_outcome(qubit: usize, outcome: Outcome) -> [u8; 9] {
	let mut bytes = [0; 9];
	bytes[..8].copy_from_slice(&u64::try_from(qubit).unwrap_or(u64::MAX).to_le_bytes());
	bytes[8] = u8::from(outcome.as_bool());
	bytes
}

/// Immutable coherent plan and native caches borrowing their collective owner.
pub struct PreparedCoherentProgram<'env, 'comm, 'runtime> {
	inner: crate::execution::PreparedRegion<'env>,
	program: Program<Executable>,
	output: RunOutput,
	output_bytes: usize,
	report: crate::PreparationReport,
	_program_storage: crate::environment::Reservation<'env>,
	pub(crate) environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	pub(crate) id: Sequence,
}
impl PreparedCoherentProgram<'_, '_, '_> {
	/// This rank's retained resources, including the structured plan and
	/// common output in addition to the finite region.
	#[must_use]
	pub const fn preparation_report(&self) -> crate::PreparationReport {
		self.report
	}
	#[must_use]
	pub const fn plan(&self) -> &Program<Executable> {
		&self.program
	}
	#[must_use]
	pub const fn prepared_oracle_bodies(&self) -> usize {
		self.inner.prepared_oracle_bodies()
	}
	/// Distinct signed matrix descriptors across direct uses and oracle bodies.
	#[must_use]
	pub const fn prepared_matrix_variants(&self) -> usize {
		self.inner.prepared_matrix_variants()
	}
	/// Physical forward and adjoint pairs allocated on this rank.
	#[must_use]
	pub const fn prepared_matrix_pairs(&self) -> usize {
		self.inner.prepared_matrix_pairs()
	}
	/// The sequence number of the step that prepared this program.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
	/// Which prepared program runs on which register is a common input: running
	/// different programs or registers on different ranks is a rejection.
	/// # Errors
	/// A rejection: different prepared/register identities or changed execution
	/// admission on any rank.
	pub fn run(&mut self, register: &mut CollectiveRegister<'_, '_, '_>) -> Result<RunOutput> {
		let environment = self.environment;
		environment.step(Operation::Run, &[], |step| {
			step.require_equal(&self.id.get().to_le_bytes());
			step.require_equal(&register.id.get().to_le_bytes());
			let token = self
				.inner
				.admit_run(register.shape(), &environment.resources.fingerprint()?)?;
			let output_storage = environment.resources.reserve(self.output_bytes)?;
			step.commit((token, output_storage), |(token, _output_storage), _| {
				self.inner.run_admitted(&mut register.inner, &token)?;
				Ok(self.output.clone())
			})
		})
	}
}
/// Static coherent admission has already rejected every outcome-dependent effect.
/// Replay classical instructions to retain the common output and step accounting.
fn coherent_output(
	program: &Program<Executable>,
	limits: crate::InterpreterLimits,
) -> Result<RunOutput> {
	use crate::language::vm::{self, QuantumBackend};
	struct Transcript;
	impl QuantumBackend for Transcript {
		type Error = Error;
		const PAYLOAD: Option<vm::PayloadHandler<Self>> = Some(|_, _, _| Ok(()));
		const ORACLE: Option<vm::OracleHandler<Self>> = Some(|_, _| Ok(()));

		fn apply_gate(&mut self, _: vm::GateRequest<'_>) -> Result<()> {
			Ok(())
		}
		fn measure(&mut self, _: usize) -> Result<bool> {
			Err(Error::Unsupported("collective measurement"))
		}
		fn reset(&mut self, _: usize) -> Result<()> {
			Err(Error::Unsupported("collective reset"))
		}
		fn barrier(&mut self, _: &[usize]) -> Result<()> {
			Ok(())
		}
	}
	vm::Interpreter::new(limits)
		.run_prepared(
			program.ssa(),
			program.dispatch(),
			&mut Transcript,
			&vm::RunInputs::default(),
			program.captures(),
		)
		.map_err(|_| Error::Value("static collective program failed classical admission"))
}
