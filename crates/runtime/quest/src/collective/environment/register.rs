//! Collective state-vector register operations and local-partition slices.
use super::CollectiveEnvironment;
use crate::collective::{ExecutionContext, Operation, Sequence, context::sealed::NativeRegister};
use crate::{
	Complex64, EnvironmentView, Error, Outcome, Probability, QubitCount, Register, Result,
	StateVector, error::BackendResult, preparation::RegisterShape, values::reserve_vec,
};

/// A distributed state vector; every public operation is a collective step.
pub struct CollectiveRegister<'env, 'comm, 'runtime> {
	pub(crate) inner: Register<'env, StateVector>,
	pub(crate) environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	pub(crate) id: Sequence,
}
impl<'r> NativeRegister<'r> for CollectiveRegister<'r, '_, '_> {
	fn native(&mut self) -> &mut Register<'r, StateVector> {
		&mut self.inner
	}
	fn require_determinate(&self) -> Result<()> {
		self.inner.require_determinate()
	}
	fn run_admitted<T, E: From<Error>>(
		&mut self,
		run: impl FnOnce(&mut Self) -> std::result::Result<T, E>,
	) -> std::result::Result<T, E> {
		// A failed native effect aborts the job before this register can be reused.
		run(self)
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
	/// Build a single-execution default `OptimizationTarget` for this register.
	/// # Errors
	/// Rejects unrepresentable local amplitude counts.
	pub fn optimization_target(&self) -> Result<quest_compile::OptimizationTarget> {
		self.deployment().default_target()
	}
	/// Build an `OptimizationTarget` with explicit execution count and cost profile.
	/// # Errors
	/// Rejects invalid execution counts or unrepresentable local amplitude counts.
	pub fn optimization_target_with(
		&self,
		expected_executions: u64,
		profile: quest_compile::CostProfile,
	) -> Result<quest_compile::OptimizationTarget> {
		self.deployment().target(expected_executions, profile)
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
