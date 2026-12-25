//! Approximation bounds and immutable optimizer request options.
use super::OptimizationTarget;
use crate::{Error, OptimizationLimits, RBig, Result};
use dashu_base::BitTest;
use dashu_int::IBig;

/// Validated mathematical error bound; its field is private to preserve sign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApproximationBudget(RBig);
impl ApproximationBudget {
	#[must_use]
	pub const fn value(&self) -> &RBig {
		&self.0
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Approximation is opt-in and keeps local and required-global claims distinct.
pub enum ApproximationMode {
	Disabled,
	Local(ApproximationBudget),
	Global(ApproximationBudget),
}
impl ApproximationMode {
	/// # Errors
	/// Rejects a nonpositive or invalid exact bound.
	pub fn local(epsilon: RBig) -> Result<Self> {
		validate_epsilon(epsilon).map(|value| Self::Local(ApproximationBudget(value)))
	}
	/// # Errors
	/// Rejects a nonpositive or invalid exact bound.
	pub fn global(epsilon: RBig) -> Result<Self> {
		validate_epsilon(epsilon).map(|value| Self::Global(ApproximationBudget(value)))
	}
}
fn validate_epsilon(epsilon: RBig) -> Result<RBig> {
	if epsilon.numerator() <= &IBig::ZERO
		|| epsilon.numerator().bit_len() > 16_384
		|| epsilon.denominator().bit_len() > 16_384
	{
		return Err(Error::Budget("approximation bound"));
	}
	Ok(epsilon)
}

/// Immutable configuration for one consuming optimizer request.
#[derive(Debug, Clone)]
pub struct OptimizationOptions {
	pub(super) target: OptimizationTarget,
	pub(super) limits: OptimizationLimits,
	pub(super) approximation: ApproximationMode,
}
impl OptimizationOptions {
	/// # Errors
	/// This version is infallible because all constituent fields have already
	/// passed their private constructors; program-specific checks occur at admission.
	pub const fn new(
		target: OptimizationTarget,
		limits: OptimizationLimits,
		approximation: ApproximationMode,
	) -> Result<Self> {
		Ok(Self {
			target,
			limits,
			approximation,
		})
	}
	#[must_use]
	pub const fn target(&self) -> &OptimizationTarget {
		&self.target
	}
	#[must_use]
	pub const fn limits(&self) -> OptimizationLimits {
		self.limits
	}
	#[must_use]
	pub const fn approximation(&self) -> &ApproximationMode {
		&self.approximation
	}
}
