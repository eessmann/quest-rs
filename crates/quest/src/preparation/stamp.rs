//! The stamp, run admission and the run token.
use super::ledger::{Admitted, PreparationInputs};
use crate::{Error, Register, RegisterKind, Result, environment::RuntimeResources};
use quest_sys::NumericalFingerprint;

/// What run admission compares: one register's environment, width and kind. It is
/// nominally `pub` only so the sealed context register trait can return it; this
/// module is private, so it cannot be named outside `quest`.
#[derive(Clone, Copy)]
pub struct RegisterShape<'env> {
	environment: &'env RuntimeResources,
	width: usize,
	density: bool,
}
impl<'env> RegisterShape<'env> {
	pub(crate) fn of<K: RegisterKind>(register: &Register<'env, K>) -> Self {
		Self {
			environment: register.resources(),
			width: register.num_qubits().get(),
			density: register.is_density(),
		}
	}
}

/// The widths a stamp admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Width {
	Exact(usize),
	/// An owner whose every operation admits its own layout against the register.
	#[cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
	Any,
}
impl Width {
	const fn admits(self, width: usize) -> bool {
		match self {
			Self::Exact(own) => own == width,
			#[cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
			Self::Any => true,
		}
	}
}

/// Environment, width and register kind: what a prepared owner recognises its
/// registers by. `density` means a density matrix is required.
pub struct Stamp<'env> {
	environment: &'env RuntimeResources,
	width: Width,
	density: bool,
}
impl<'env> Stamp<'env> {
	const fn new(environment: &'env RuntimeResources, width: Width, density: bool) -> Self {
		Self {
			environment,
			width,
			density,
		}
	}
	/// State vectors of exactly this width, for an owner with no numerical admission.
	#[cfg(feature = "qsvt")]
	pub(crate) const fn state_vector(environment: &'env RuntimeResources, width: usize) -> Self {
		Self::new(environment, Width::Exact(width), false)
	}
	/// Run admission, pure: a register of another environment, width or kind is a
	/// `RegisterMismatch`.
	pub(crate) fn admit_run(&self, register: RegisterShape<'_>) -> Result<RunToken<'env>> {
		if !std::ptr::eq(self.environment, register.environment)
			|| !self.width.admits(register.width)
			|| (self.density && !register.density)
		{
			return Err(Error::RegisterMismatch);
		}
		Ok(RunToken {
			environment: self.environment,
			width: Some(register.width),
			density: register.density,
		})
	}
	/// Preparation admission for a composite: the root's token must be valid for the
	/// part, so the part never fails on identity during a run.
	#[cfg(any(test, feature = "qsvt"))]
	pub(crate) fn covers(&self, part: &Stamp<'_>) -> Result<()> {
		if !std::ptr::eq(self.environment, part.environment)
			|| self.width != part.width
			|| (part.density && !self.density)
		{
			return Err(Error::RegisterMismatch);
		}
		Ok(())
	}
	/// A part takes its root's token instead of admitting again.
	pub(crate) fn accepts(&self, token: &RunToken<'_>) -> bool {
		std::ptr::eq(self.environment, token.environment)
			&& token.width.is_none_or(|width| self.width.admits(width))
			&& (token.density || !self.density)
	}
}

/// For an owner whose resources passed numerical admission: its stamp also freezes
/// the fingerprint, so its run admission cannot be called without the current one.
pub struct NumericalStamp<'env> {
	shape: Stamp<'env>,
	fingerprint: NumericalFingerprint,
}
impl<'env> NumericalStamp<'env> {
	/// The register kind comes from what the ledger admitted.
	pub(crate) const fn new(
		environment: &'env RuntimeResources,
		width: usize,
		admitted: &Admitted,
		inputs: &PreparationInputs,
	) -> Self {
		Self {
			shape: Stamp::new(
				environment,
				Width::Exact(width),
				admitted.requires_density(),
			),
			fingerprint: inputs.fingerprint,
		}
	}
	/// State vectors of any width: each operation admits its own layout.
	#[cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
	pub(crate) const fn any_width(
		environment: &'env RuntimeResources,
		inputs: &PreparationInputs,
	) -> Self {
		Self {
			shape: Stamp::new(environment, Width::Any, false),
			fingerprint: inputs.fingerprint,
		}
	}
	pub(crate) const fn environment(&self) -> &'env RuntimeResources {
		self.shape.environment
	}
	pub(crate) const fn requires_density(&self) -> bool {
		self.shape.density
	}
	fn check(&self, current: &NumericalFingerprint) -> Result<()> {
		if *current != self.fingerprint {
			return Err(Error::ConfigurationChanged);
		}
		Ok(())
	}
	/// Run admission, pure: the caller reads the current fingerprint.
	pub(crate) fn admit_run(
		&self,
		register: RegisterShape<'_>,
		current: &NumericalFingerprint,
	) -> Result<RunToken<'env>> {
		let token = self.shape.admit_run(register)?;
		self.check(current)?;
		Ok(token)
	}
	/// Environment-only run admission, for an owner that makes its own registers of
	/// this stamp's shape (`sample_zeroed`), or touches none: before any storage,
	/// seeding or register.
	pub(crate) fn admit_environment(
		&self,
		current: &NumericalFingerprint,
	) -> Result<RunToken<'env>> {
		self.check(current)?;
		Ok(RunToken {
			environment: self.shape.environment,
			width: match self.shape.width {
				Width::Exact(width) => Some(width),
				#[cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
				Width::Any => None,
			},
			density: self.shape.density,
		})
	}
	/// Shape coverage, plus the same frozen fingerprint.
	#[cfg(any(test, feature = "qsvt"))]
	pub(crate) fn covers(&self, part: &NumericalStamp<'_>) -> Result<()> {
		self.shape.covers(&part.shape)?;
		if part.fingerprint != self.fingerprint {
			return Err(Error::ConfigurationChanged);
		}
		Ok(())
	}
	/// A part takes its root's token instead of admitting again.
	pub(crate) fn accepts(&self, token: &RunToken<'_>) -> bool {
		self.shape.accepts(token)
	}
}

/// Proof that run admission passed, for registers of one shape in one environment.
/// Only a stamp mints one: its fields are private here, and it is not `Clone`. It
/// borrows neither the register nor the owner, so a native effect can hold `&mut`
/// on both beside it. The parts of an owner tree take `&RunToken`.
pub struct RunToken<'env> {
	environment: &'env RuntimeResources,
	width: Option<usize>,
	density: bool,
}
impl RunToken<'_> {
	/// A check at native entry: the register is one this token admitted.
	pub(crate) fn is_for(&self, register: RegisterShape<'_>) -> bool {
		std::ptr::eq(self.environment, register.environment)
			&& self.width.is_none_or(|width| width == register.width)
			&& self.density == register.density
	}
}
/// A run token is never `Clone`, and so never `Copy`: this fails to compile if it ever
/// becomes one.
const _: fn() = || {
	trait AmbiguousIfClone<A> {
		fn check() {}
	}
	impl<T: ?Sized> AmbiguousIfClone<()> for T {}
	impl<T: Clone> AmbiguousIfClone<u8> for T {}
	let _ = <RunToken<'static> as AmbiguousIfClone<_>>::check;
};

#[cfg(test)]
pub(super) mod tests {
	use super::*;
	use crate::{ExecutionMode, MemoryBudget};
	use googletest::prelude::*;

	/// A runtime owner with no native runtime behind it: stamps only compare identity.
	pub(in crate::preparation) fn resources(budget: usize) -> RuntimeResources {
		RuntimeResources::new_local(
			quest_sys::QuestEnvironment {
				is_multithreaded: false,
				is_gpu_accelerated: false,
				is_distributed: false,
				is_mpi_user_owned: false,
				is_cu_quantum_enabled: false,
				is_gpu_sharing_enabled: 0,
				is_mpi_gpu_aware: 0,
				rank: 0,
				num_nodes: 1,
			},
			MemoryBudget::new(budget),
			ExecutionMode::Disabled,
			ExecutionMode::Disabled,
		)
	}
	pub(in crate::preparation) const fn fingerprint(epsilon: f64) -> NumericalFingerprint {
		NumericalFingerprint {
			rounding_mode: 0,
			simd_control: 0,
			round_to_nearest: true,
			flush_to_zero: false,
			denormals_are_zero: false,
			underflow_control_supported: true,
			validation_epsilon: epsilon,
		}
	}
	const fn shape(
		environment: &RuntimeResources,
		width: usize,
		density: bool,
	) -> RegisterShape<'_> {
		RegisterShape {
			environment,
			width,
			density,
		}
	}
	fn stamp(
		environment: &RuntimeResources,
		width: usize,
		density: bool,
		epsilon: f64,
	) -> NumericalStamp<'_> {
		NumericalStamp {
			shape: Stamp::new(environment, Width::Exact(width), density),
			fingerprint: fingerprint(epsilon),
		}
	}

	#[gtest]
	fn run_admission_returns_a_token_for_its_own_register_shape() -> googletest::Result<()> {
		let environment = resources(1 << 20);
		let stamp = stamp(&environment, 3, false, 1e-12);
		let state = shape(&environment, 3, false);
		let token = stamp.admit_run(state, &fingerprint(1e-12))?;
		expect_true!(token.is_for(state));
		expect_true!(stamp.accepts(&token));
		// A stamp that needs no density matrix also runs on one.
		let density = shape(&environment, 3, true);
		expect_true!(
			stamp
				.admit_run(density, &fingerprint(1e-12))?
				.is_for(density)
		);
		Ok(())
	}

	#[gtest]
	fn run_admission_rejects_another_register_shape_or_configuration() {
		let environment = resources(1 << 20);
		let other = resources(1 << 20);
		let current = fingerprint(1e-12);
		let state = stamp(&environment, 3, false, 1e-12);
		let density = stamp(&environment, 3, true, 1e-12);
		for result in [
			state.admit_run(shape(&other, 3, false), &current),
			state.admit_run(shape(&environment, 4, false), &current),
			density.admit_run(shape(&environment, 3, false), &current),
		] {
			expect_true!(matches!(result, Err(Error::RegisterMismatch)));
		}
		expect_true!(matches!(
			state.admit_run(shape(&environment, 3, false), &fingerprint(2e-12)),
			Err(Error::ConfigurationChanged)
		));
	}

	#[gtest]
	fn environment_only_admission_checks_the_fingerprint_alone() -> googletest::Result<()> {
		let environment = resources(1 << 20);
		let stamp = stamp(&environment, 2, true, 1e-12);
		expect_true!(matches!(
			stamp.admit_environment(&fingerprint(2e-12)),
			Err(Error::ConfigurationChanged)
		));
		let token = stamp.admit_environment(&fingerprint(1e-12))?;
		expect_true!(token.is_for(shape(&environment, 2, true)));
		expect_false!(token.is_for(shape(&environment, 2, false)));
		Ok(())
	}

	#[gtest]
	fn a_composite_rejects_a_part_its_token_would_not_admit() {
		let environment = resources(1 << 20);
		let other = resources(1 << 20);
		let root = stamp(&environment, 3, false, 1e-12);
		expect_that!(
			root.covers(&stamp(&environment, 3, false, 1e-12)),
			ok(anything())
		);
		for part in [
			stamp(&other, 3, false, 1e-12),
			stamp(&environment, 4, false, 1e-12),
			stamp(&environment, 3, true, 1e-12),
		] {
			expect_that!(root.covers(&part), err(pat!(Error::RegisterMismatch)));
		}
		expect_that!(
			root.covers(&stamp(&environment, 3, false, 2e-12)),
			err(pat!(Error::ConfigurationChanged))
		);
		// A root that requires a density matrix covers a part that does not.
		let density_root = stamp(&environment, 3, true, 1e-12);
		expect_that!(
			density_root.covers(&stamp(&environment, 3, false, 1e-12)),
			ok(anything())
		);
	}
}
