//! Stamps, deployment-bound run admission, and split non-cloneable run tokens.
use super::ledger::{Admitted, PreparationInputs};
use crate::{
	Error, Register, RegisterDeployment, RegisterKind, Result, environment::RuntimeResources,
};
use quest_compile::DeploymentSnapshot;
use quest_sys::NumericalFingerprint;

/// What run admission compares: one register's environment and full native deployment.
/// It is nominally `pub` only so the sealed context register trait can return it; this
/// module is private, so it cannot be named outside `quest`.
#[derive(Clone, Copy)]
pub struct RegisterShape<'env> {
	environment: &'env RuntimeResources,
	deployment: RegisterDeployment,
}
impl<'env> RegisterShape<'env> {
	pub(crate) fn of<K: RegisterKind>(register: &Register<'env, K>) -> Self {
		Self {
			environment: register.resources(),
			deployment: register.deployment(),
		}
	}
	pub(crate) const fn width(self) -> usize {
		self.deployment.width()
	}
	pub(crate) const fn density(self) -> bool {
		self.deployment.is_density_matrix()
	}
	pub(crate) const fn deployment(self) -> RegisterDeployment {
		self.deployment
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

fn check_deployment_match(
	required: Option<DeploymentSnapshot>,
	actual: RegisterDeployment,
) -> Result<()> {
	let Some(required) = required else {
		return Ok(());
	};
	let snapshot = actual.compiler_snapshot()?;
	if snapshot != required {
		return Err(Error::DeploymentMismatch {
			reason: "register deployment differs from target publication deployment",
		});
	}
	Ok(())
}

/// Environment, width, register kind, and optional required target deployment.
pub struct Stamp<'env> {
	environment: &'env RuntimeResources,
	width: Width,
	density: bool,
	required_deployment: Option<DeploymentSnapshot>,
}
impl<'env> Stamp<'env> {
	const fn new(
		environment: &'env RuntimeResources,
		width: Width,
		density: bool,
		required_deployment: Option<DeploymentSnapshot>,
	) -> Self {
		Self {
			environment,
			width,
			density,
			required_deployment,
		}
	}
	/// State vectors of exactly this width, for an owner with no numerical admission.
	#[cfg(feature = "qsvt")]
	pub(crate) const fn state_vector(environment: &'env RuntimeResources, width: usize) -> Self {
		Self::new(environment, Width::Exact(width), false, None)
	}
	#[cfg(test)]
	pub(crate) const fn required_deployment(&self) -> Option<DeploymentSnapshot> {
		self.required_deployment
	}
	/// Run admission, pure: a register of another environment, width or kind is a
	/// `RegisterMismatch`; a mismatch against a target publication deployment is a
	/// `DeploymentMismatch`.
	pub(crate) fn admit_run(&self, register: RegisterShape<'_>) -> Result<ShapeRunToken<'env>> {
		if !std::ptr::eq(self.environment, register.environment)
			|| !self.width.admits(register.width())
			|| (self.density && !register.density())
		{
			return Err(Error::RegisterMismatch);
		}
		check_deployment_match(self.required_deployment, register.deployment())?;
		Ok(ShapeRunToken {
			environment: self.environment,
			width: Some(register.width()),
			density: register.density(),
			deployment: Some(register.deployment()),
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
		if let Some(part_req) = part.required_deployment {
			if self.required_deployment != Some(part_req) {
				return Err(Error::DeploymentMismatch {
					reason: "composite root does not cover part target deployment",
				});
			}
		}
		Ok(())
	}
	/// Unconditional release-active check that `token` authorizes `register` for this stamp.
	pub(crate) fn verify_token(
		&self,
		token: &ShapeRunToken<'_>,
		register: RegisterShape<'_>,
	) -> Result<()> {
		if !std::ptr::eq(self.environment, token.environment)
			|| !token.width.is_none_or(|width| self.width.admits(width))
			|| (!token.density && self.density)
			|| !token.is_for(register)
		{
			return Err(Error::RegisterMismatch);
		}
		check_deployment_match(self.required_deployment, register.deployment())
	}
}

/// For an owner whose resources passed numerical admission: its stamp freezes the
/// numerical fingerprint and optional target deployment.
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
		required_deployment: Option<DeploymentSnapshot>,
	) -> Self {
		Self {
			shape: Stamp::new(
				environment,
				Width::Exact(width),
				admitted.requires_density(),
				required_deployment,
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
			shape: Stamp::new(environment, Width::Any, false, None),
			fingerprint: inputs.fingerprint,
		}
	}
	pub(crate) const fn environment(&self) -> &'env RuntimeResources {
		self.shape.environment
	}
	pub(crate) const fn requires_density(&self) -> bool {
		self.shape.density
	}
	pub(crate) const fn required_deployment(&self) -> Option<DeploymentSnapshot> {
		self.shape.required_deployment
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
	) -> Result<NumericalRunToken<'env>> {
		let shape = self.shape.admit_run(register)?;
		self.check(current)?;
		Ok(NumericalRunToken {
			shape,
			fingerprint: self.fingerprint,
		})
	}
	/// Environment-only run admission, for an owner that makes its own registers of
	/// this stamp's shape (`sample_zeroed`), or touches none: before any storage,
	/// seeding or register.
	pub(crate) fn admit_environment(
		&self,
		current: &NumericalFingerprint,
	) -> Result<NumericalRunToken<'env>> {
		self.check(current)?;
		Ok(NumericalRunToken {
			shape: ShapeRunToken {
				environment: self.shape.environment,
				width: match self.shape.width {
					Width::Exact(width) => Some(width),
					#[cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
					Width::Any => None,
				},
				density: self.shape.density,
				deployment: None,
			},
			fingerprint: self.fingerprint,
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
	/// Unconditional release-active check that a `NumericalRunToken` authorizes
	/// `register` under this stamp's shape, required deployment, and frozen fingerprint.
	pub(crate) fn verify_token(
		&self,
		token: &NumericalRunToken<'_>,
		register: RegisterShape<'_>,
	) -> Result<()> {
		if token.fingerprint != self.fingerprint {
			return Err(Error::ConfigurationChanged);
		}
		self.shape.verify_token(&token.shape, register)
	}
}

/// Proof that shape and optional deployment admission passed (no numerical fingerprint).
/// Never `Clone` or `Copy`.
pub struct ShapeRunToken<'env> {
	environment: &'env RuntimeResources,
	width: Option<usize>,
	density: bool,
	deployment: Option<RegisterDeployment>,
}
impl ShapeRunToken<'_> {
	/// A check at native entry: the register is one this token admitted.
	pub(crate) fn is_for(&self, register: RegisterShape<'_>) -> bool {
		std::ptr::eq(self.environment, register.environment)
			&& self.width.is_none_or(|width| width == register.width())
			&& self.density == register.density()
			&& self
				.deployment
				.is_none_or(|expected| expected == register.deployment())
	}
}

/// Proof that shape, optional deployment, AND frozen numerical fingerprint admission
/// passed. Cannot be forged from a `ShapeRunToken`; exposes only a one-way borrow
/// downgrade via [`Self::shape_token`]. Never `Clone` or `Copy`.
pub struct NumericalRunToken<'env> {
	shape: ShapeRunToken<'env>,
	fingerprint: NumericalFingerprint,
}
impl<'env> NumericalRunToken<'env> {
	/// One-way borrow downgrade for shape-only sub-operations.
	#[cfg(test)]
	pub(crate) const fn shape_token(&self) -> &ShapeRunToken<'env> {
		&self.shape
	}
	/// Verify register compatibility for environment-only tokens that allocate their own register.
	#[cfg(test)]
	pub(crate) fn is_for(&self, register: RegisterShape<'_>) -> bool {
		self.shape.is_for(register)
	}
}

/// Neither run token may ever become `Clone` (and therefore never `Copy`).
const _: fn() = || {
	trait AmbiguousIfClone<A> {
		fn check() {}
	}
	impl<T: ?Sized> AmbiguousIfClone<()> for T {}
	impl<T: Clone> AmbiguousIfClone<u8> for T {}
	let _ = <ShapeRunToken<'static> as AmbiguousIfClone<_>>::check;
	let _ = <NumericalRunToken<'static> as AmbiguousIfClone<_>>::check;
};

#[cfg(test)]
pub(super) mod tests {
	use super::*;
	use crate::{ExecutionMode, MemoryBudget};
	use googletest::prelude::*;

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
			deployment: RegisterDeployment::synthetic(width, density, false),
		}
	}
	fn stamp(
		environment: &RuntimeResources,
		width: usize,
		density: bool,
		epsilon: f64,
	) -> NumericalStamp<'_> {
		NumericalStamp {
			shape: Stamp::new(environment, Width::Exact(width), density, None),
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
		expect_true!(stamp.verify_token(&token, state).is_ok());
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
	fn run_admission_rejects_another_register_shape_deployment_or_configuration() {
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

		let required = RegisterDeployment::synthetic(3, false, false)
			.compiler_snapshot()
			.unwrap();
		let pinned = NumericalStamp {
			shape: Stamp::new(&environment, Width::Exact(3), false, Some(required)),
			fingerprint: current,
		};
		let gpu_shape = RegisterShape {
			environment: &environment,
			deployment: RegisterDeployment::synthetic(3, false, true),
		};
		expect_true!(matches!(
			pinned.admit_run(gpu_shape, &current),
			Err(Error::DeploymentMismatch { .. })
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
		let density_root = stamp(&environment, 3, true, 1e-12);
		expect_that!(
			density_root.covers(&stamp(&environment, 3, false, 1e-12)),
			ok(anything())
		);
	}

	#[gtest]
	fn verify_token_rejects_mismatched_shape_deployment_and_fingerprint_unconditionally()
	-> googletest::Result<()> {
		let environment = resources(1 << 20);
		let other = resources(1 << 20);
		let current = fingerprint(1e-12);
		let state_shape = shape(&environment, 3, false);
		let other_shape = shape(&other, 3, false);
		let wider_shape = shape(&environment, 4, false);
		let gpu_shape = RegisterShape {
			environment: &environment,
			deployment: RegisterDeployment::synthetic(3, false, true),
		};

		let state_stamp = stamp(&environment, 3, false, 1e-12);
		let drifted_stamp = stamp(&environment, 3, false, 2e-12);
		let token = state_stamp.admit_run(state_shape, &current)?;
		expect_true!(state_stamp.verify_token(&token, state_shape).is_ok());
		expect_true!(matches!(
			state_stamp.verify_token(&token, other_shape),
			Err(Error::RegisterMismatch)
		));
		expect_true!(matches!(
			state_stamp.verify_token(&token, wider_shape),
			Err(Error::RegisterMismatch)
		));
		expect_true!(matches!(
			drifted_stamp.verify_token(&token, state_shape),
			Err(Error::ConfigurationChanged)
		));

		// One-way borrow downgrade works for shape-only stamps.
		let shape_stamp = Stamp::state_vector(&environment, 3);
		expect_true!(shape_stamp.required_deployment().is_none());
		expect_true!(
			shape_stamp
				.verify_token(token.shape_token(), state_shape)
				.is_ok()
		);
		expect_true!(matches!(
			shape_stamp.verify_token(token.shape_token(), gpu_shape),
			Err(Error::RegisterMismatch)
		));
		Ok(())
	}
}
