//! Environment-bound native registers, deployment snapshots and packing helpers.
mod density_matrix;
mod deployment;
mod packing;
mod state_vector;

pub use deployment::RegisterDeployment;
pub use packing::pack;
#[cfg(feature = "qsvt")]
pub use packing::{matrix, pack_matrix};

use crate::{Complex64, Error, Outcome, Probability, QubitCount, Result};
use crate::{
	environment::{EnvironmentView, Reservation, RuntimeResources},
	error::BackendResult,
	values::bytes_for,
};
use cxx::UniquePtr;
use std::{marker::PhantomData, pin::Pin};

mod sealed {
	pub trait Kind {
		const DENSITY: bool;
	}
}
pub trait RegisterKind: sealed::Kind {}
#[derive(Debug)]
pub struct StateVector;
#[derive(Debug)]
pub struct DensityMatrix;
impl sealed::Kind for StateVector {
	const DENSITY: bool = false;
}
impl sealed::Kind for DensityMatrix {
	const DENSITY: bool = true;
}
impl RegisterKind for StateVector {}
impl RegisterKind for DensityMatrix {}

/// A native register tied to its active environment. Cloning is explicit and deep.
///
/// A failed run leaves the state indeterminate, including when a panic
/// unwinds through a run after admission. Reads, edits, copies and further
/// runs return [`Error::IndeterminateRegister`] until successful initialization
/// or [`Self::accept_indeterminate_state`]. Shape and deployment remain available.
pub struct Register<'env, K: RegisterKind> {
	// Declaration order ensures native destruction precedes releasing accounting.
	pub(crate) native: UniquePtr<quest_sys::Qureg>,
	reservation: Reservation<'env>,
	count: QubitCount,
	deployment: RegisterDeployment,
	indeterminate: bool,
	kind: PhantomData<K>,
}

// A run can invoke caller code. Guard both an ordinary error and an unwind
// without catching the panic or blocking register use inside the run.
struct RunGuard<'run, 'env, K: RegisterKind> {
	register: &'run mut Register<'env, K>,
	succeeded: bool,
}
impl<K: RegisterKind> Drop for RunGuard<'_, '_, K> {
	fn drop(&mut self) {
		if !self.succeeded {
			self.register.indeterminate = true;
		}
	}
}

impl<'env, K: RegisterKind> Register<'env, K> {
	pub(crate) fn allocate(environment: &'env RuntimeResources, count: QubitCount) -> Result<Self> {
		let reservation = Self::admit_allocation(environment, count)?;
		Self::allocate_admitted(reservation, count)
	}
	pub(crate) fn admit_allocation(
		environment: &'env RuntimeResources,
		count: QubitCount,
	) -> Result<Reservation<'env>> {
		let entries = if K::DENSITY {
			count
				.dimension()
				.checked_mul(count.dimension())
				.ok_or(Error::Overflow)?
		} else {
			count.dimension()
		};
		// Include native state and workspace copies, on host and (when enabled) device.
		environment.reserve(bytes_for(
			entries,
			if environment.capabilities().gpu { 8 } else { 4 },
		)?)
	}
	pub(crate) fn allocate_admitted(
		reservation: Reservation<'env>,
		count: QubitCount,
	) -> Result<Self> {
		let (distribution, gpu, threads) = reservation.environment.register_allocation_modes();
		let native = quest_sys::create_custom_qureg(
			count.native(),
			i32::from(K::DENSITY),
			distribution,
			gpu,
			threads,
		)
		.context("allocating register")?;
		let deployment = RegisterDeployment::from_native(
			quest_sys::get_qureg_deployment(&native).context("reading register deployment")?,
			K::DENSITY,
			count.get(),
		)?;
		Ok(Self {
			native,
			reservation,
			count,
			deployment,
			indeterminate: false,
			kind: PhantomData,
		})
	}
	#[must_use]
	#[cfg(feature = "qsvt")]
	pub(crate) const fn accounted_bytes(&self) -> usize {
		self.reservation.bytes()
	}
	#[must_use]
	pub const fn num_qubits(&self) -> QubitCount {
		self.count
	}
	#[must_use]
	pub const fn deployment(&self) -> RegisterDeployment {
		self.deployment
	}
	/// Build a single-execution default `OptimizationTarget` for this register.
	/// # Errors
	/// Rejects unrepresentable local amplitude counts.
	pub fn optimization_target(&self) -> Result<quest_compile::OptimizationTarget> {
		self.deployment.default_target()
	}
	/// Build an `OptimizationTarget` with explicit execution count and cost profile.
	/// # Errors
	/// Rejects invalid execution counts or unrepresentable local amplitude counts.
	pub fn optimization_target_with(
		&self,
		expected_executions: u64,
		profile: quest_compile::CostProfile,
	) -> Result<quest_compile::OptimizationTarget> {
		self.deployment.target(expected_executions, profile)
	}
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.count.dimension()
	}
	#[must_use]
	pub const fn environment(&self) -> EnvironmentView<'env> {
		EnvironmentView {
			resources: self.resources(),
		}
	}
	/// Check a matrix against this actual native deployment and concurrent resources.
	/// No native matrix is allocated. Forward/adjoint and staging storage are
	/// included in the returned conservative rank/node peak evidence.
	/// # Errors
	/// Rejects incompatible deployments, signed-index limits or rank/node budgets.
	pub fn admit_native_matrix(
		&self,
		kind: crate::native_admission::MatrixKind,
		matrix_qubits: usize,
		distributed_diagonal: bool,
		ranks_per_node: usize,
		node_budget: crate::MemoryBudget,
	) -> Result<crate::native_admission::MatrixAdmission> {
		let request = crate::native_admission::MatrixRequest {
			kind,
			matrix_qubits,
			register_qubits: self.deployment.width(),
			density: self.deployment.is_density_matrix(),
			ranks: self.deployment.nodes(),
			ranks_per_node,
			gpu: self.deployment.is_gpu_accelerated(),
			distributed_diagonal,
			concurrent_bytes: self.resources().allocated_bytes(),
		};
		let evidence = request.admit(self.resources().memory_budget(), node_budget)?;
		if evidence.local_register_elements != self.deployment.local_amplitudes() {
			return Err(Error::Value(
				"native matrix admission disagrees with register partition",
			));
		}
		Ok(evidence)
	}
	pub(crate) const fn resources(&self) -> &'env RuntimeResources {
		self.reservation.environment
	}
	#[expect(
		clippy::unused_self,
		reason = "The receiver infers the sealed register kind at execution call sites"
	)]
	pub(crate) const fn is_density(&self) -> bool {
		K::DENSITY
	}
	/// Explicitly accept the unspecified state left by a failed run for debugging.
	///
	/// This enables state access and further runs without touching native storage.
	/// It makes no guarantee about the stored amplitudes or normalization. Prefer
	/// [`Self::init_zero`], [`Self::init_plus`] or [`Self::init_pure`] for a known state.
	pub const fn accept_indeterminate_state(&mut self) {
		self.indeterminate = false;
	}

	pub(crate) const fn require_determinate(&self) -> Result<()> {
		if self.indeterminate {
			Err(Error::IndeterminateRegister)
		} else {
			Ok(())
		}
	}

	/// Enter only after admission. Even failures before the first effect count.
	pub(crate) fn run_admitted<T, E: From<Error>>(
		&mut self,
		run: impl FnOnce(&mut Self) -> std::result::Result<T, E>,
	) -> std::result::Result<T, E> {
		self.require_determinate()?;
		let mut guard = RunGuard {
			register: self,
			succeeded: false,
		};
		let output = run(guard.register)?;
		guard.succeeded = true;
		Ok(output)
	}

	/// Reinitialize a private working register from a prepared state. A failed
	/// restore during a committed run cannot make the destination usable.
	#[cfg(feature = "qsvt")]
	pub(crate) fn restore(&mut self, source: &Self, operation: &'static str) -> Result<()> {
		source.require_determinate()?;
		let restored = quest_sys::set_qureg_to_clone(self.pin(), &source.native).context(operation);
		self.indeterminate = restored.is_err();
		restored
	}

	pub(crate) fn pin(&mut self) -> Pin<&mut quest_sys::Qureg> {
		self.native.pin_mut()
	}
	pub(crate) fn check_qubit(&self, qubit: usize) -> Result<i32> {
		self.require_determinate()?;
		if qubit >= self.count.get() {
			Err(Error::Index {
				index: qubit,
				bound: self.count.get(),
			})
		} else {
			i32::try_from(qubit).map_err(|_| Error::Overflow)
		}
	}
	/// # Errors
	/// Propagates native initialization failure.
	pub fn init_zero(&mut self) -> Result<()> {
		quest_sys::init_zero_state(self.pin()).context("initializing zero state")?;
		self.indeterminate = false;
		Ok(())
	}
	/// # Errors
	/// Propagates native initialization failure.
	pub fn init_plus(&mut self) -> Result<()> {
		quest_sys::init_plus_state(self.pin()).context("initializing plus state")?;
		self.indeterminate = false;
		Ok(())
	}
	/// # Errors
	/// Rejects incorrect amplitude counts, nonfinite entries, resource limits, or native initialization failure.
	pub fn init_pure(&mut self, amplitudes: &[Complex64]) -> Result<()> {
		if amplitudes.len() != self.dimension() {
			return Err(Error::Value("pure-state amplitude count must be 2^qubits"));
		}
		let _scratch = self.resources().reserve(bytes_for(amplitudes.len(), 3)?)?;
		let buffer = pack(amplitudes.iter().copied(), amplitudes.len())?;
		quest_sys::init_arbitrary_pure_state(self.pin(), &buffer)
			.context("initializing pure state")?;
		self.indeterminate = false;
		Ok(())
	}
	/// # Errors
	/// Rejects an out-of-range qubit or native gate failure.
	pub fn h(&mut self, qubit: usize) -> Result<()> {
		let q = self.check_qubit(qubit)?;
		quest_sys::apply_hadamard(self.pin(), q).context("applying H")
	}
	/// # Errors
	/// Rejects an out-of-range qubit or native gate failure.
	pub fn x(&mut self, qubit: usize) -> Result<()> {
		let q = self.check_qubit(qubit)?;
		quest_sys::apply_pauli_x(self.pin(), q).context("applying X")
	}
	/// # Errors
	/// Rejects an out-of-range qubit or native gate failure.
	pub fn y(&mut self, qubit: usize) -> Result<()> {
		let q = self.check_qubit(qubit)?;
		quest_sys::apply_pauli_y(self.pin(), q).context("applying Y")
	}
	/// # Errors
	/// Rejects an out-of-range qubit or native gate failure.
	pub fn z(&mut self, qubit: usize) -> Result<()> {
		let q = self.check_qubit(qubit)?;
		quest_sys::apply_pauli_z(self.pin(), q).context("applying Z")
	}
	/// # Errors
	/// Rejects out-of-range or overlapping qubits and native gate failure.
	pub fn cx(&mut self, control: usize, target: usize) -> Result<()> {
		let c = self.check_qubit(control)?;
		let t = self.check_qubit(target)?;
		if c == t {
			return Err(Error::Value("control and target must be distinct"));
		}
		quest_sys::apply_controlled_pauli_x(self.pin(), c, t).context("applying CX")
	}
	/// # Errors
	/// Rejects out-of-range qubits, invalid native outcomes, or native measurement failure.
	pub fn measure(&mut self, qubit: usize) -> Result<Outcome> {
		let q = self.check_qubit(qubit)?;
		match quest_sys::apply_qubit_measurement(self.pin(), q).context("measuring qubit")? {
			0 => Ok(Outcome::Zero),
			1 => Ok(Outcome::One),
			_ => Err(Error::Value("backend returned an invalid outcome")),
		}
	}
	/// # Errors
	/// Rejects out-of-range qubits, invalid probabilities, or native calculation failure.
	pub fn probability(&self, qubit: usize, outcome: Outcome) -> Result<Probability> {
		let q = self.check_qubit(qubit)?;
		Probability::new(
			quest_sys::calc_prob_of_qubit_outcome(&self.native, q, i32::from(outcome.as_bool()))
				.context("calculating outcome probability")?,
		)
	}
	/// # Errors
	/// Propagates native probability calculation failure.
	pub fn total_probability(&self) -> Result<f64> {
		self.require_determinate()?;
		quest_sys::calc_total_prob(&self.native).context("calculating total probability")
	}
	/// # Errors
	/// Rejects allocation overflow, memory budget exhaustion, or native clone failure.
	pub fn try_clone(&self) -> Result<Self> {
		self.require_determinate()?;
		let reservation = Self::admit_allocation(self.resources(), self.count)?;
		let native = quest_sys::create_clone_qureg(&self.native).context("cloning register")?;
		let deployment = RegisterDeployment::from_native(
			quest_sys::get_qureg_deployment(&native)
				.context("reading cloned register deployment")?,
			K::DENSITY,
			self.count.get(),
		)?;
		Ok(Self {
			native,
			reservation,
			count: self.count,
			deployment,
			indeterminate: false,
			kind: PhantomData,
		})
	}
}
