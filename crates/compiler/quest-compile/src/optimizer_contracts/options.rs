//! Approximation bounds and immutable optimizer request options.
use super::OptimizationTarget;
use crate::{Error, OptimizationLimits, RBig, Result, TerminalOptions};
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

/// Immutable configuration for one consuming target optimization request.
#[derive(Debug, Clone)]
pub struct TargetOptions {
	pub(crate) target: OptimizationTarget,
	pub(crate) limits: OptimizationLimits,
	pub(crate) approximation: ApproximationMode,
	pub(crate) terminal: TerminalOptions,
}
impl TargetOptions {
	#[must_use]
	pub const fn new(
		target: OptimizationTarget,
		limits: OptimizationLimits,
		approximation: ApproximationMode,
		terminal: TerminalOptions,
	) -> Self {
		Self {
			target,
			limits,
			approximation,
			terminal,
		}
	}
	/// Construct default limits, disabled approximation, and default terminal options for `target`.
	#[must_use]
	pub fn default_for(target: OptimizationTarget) -> Self {
		Self {
			target,
			limits: OptimizationLimits::default(),
			approximation: ApproximationMode::Disabled,
			terminal: TerminalOptions::default(),
		}
	}
	#[must_use]
	pub const fn with_limits(mut self, limits: OptimizationLimits) -> Self {
		self.limits = limits;
		self
	}
	#[must_use]
	pub fn with_approximation(mut self, approximation: ApproximationMode) -> Self {
		self.approximation = approximation;
		self
	}
	#[must_use]
	pub const fn with_terminal(mut self, terminal: TerminalOptions) -> Self {
		self.terminal = terminal;
		self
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
	#[must_use]
	pub const fn terminal(&self) -> TerminalOptions {
		self.terminal
	}
}
