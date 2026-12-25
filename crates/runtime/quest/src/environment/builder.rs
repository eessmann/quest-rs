//! Execution mode selection, capability snapshots and environment builder.
use super::lifecycle::{Environment, RuntimeResources};
use crate::error::BackendResult;
use crate::{Error, MemoryBudget, Result};
use std::cell::Cell;

/// Selection of native environment and per-register GPU or threading modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
	/// Let `QuEST` choose each register's deployment using its native thresholds.
	Auto,
	/// Require this feature for the environment and each register.
	Enabled,
	/// Disable this feature for the environment and each register.
	Disabled,
}
impl ExecutionMode {
	pub(super) const fn native_flag(self) -> i32 {
		match self {
			Self::Auto => -1,
			Self::Enabled => 1,
			Self::Disabled => 0,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "Independent native feature flags are a capability snapshot, not mutually exclusive states"
)]
pub struct Capabilities {
	pub gpu: bool,
	pub multithreaded: bool,
	pub distributed: bool,
	pub cu_quantum: bool,
}

pub struct EnvironmentBuilder {
	gpu: ExecutionMode,
	threads: ExecutionMode,
	distribution: ExecutionMode,
	budget: MemoryBudget,
}
impl Default for EnvironmentBuilder {
	fn default() -> Self {
		Self {
			gpu: ExecutionMode::Disabled,
			threads: ExecutionMode::Disabled,
			distribution: ExecutionMode::Disabled,
			budget: MemoryBudget::default(),
		}
	}
}
impl EnvironmentBuilder {
	/// Set GPU use for the environment and all registers. `Auto` lets `QuEST`
	/// choose each register's actual GPU deployment independently.
	#[must_use]
	pub const fn gpu(mut self, mode: ExecutionMode) -> Self {
		self.gpu = mode;
		self
	}
	/// Set threading for the environment and all registers. `Auto` lets `QuEST`
	/// choose each register's actual threading deployment independently.
	#[must_use]
	pub const fn multithreading(mut self, mode: ExecutionMode) -> Self {
		self.threads = mode;
		self
	}
	#[must_use]
	pub const fn distribution(mut self, mode: ExecutionMode) -> Self {
		self.distribution = mode;
		self
	}
	#[must_use]
	pub const fn memory_budget(mut self, budget: MemoryBudget) -> Self {
		self.budget = budget;
		self
	}
	/// Enter native initialization at most once per process.
	///
	/// Configuration checks before native entry do not consume this attempt.
	/// Once native initialization starts, even a failure permanently prevents
	/// another attempt. Dropping the returned owner ends this runtime forever.
	///
	/// # Errors
	/// Rejects unsupported distribution, unavailable native modes, previous
	/// initialization attempts, or native environment initialization failures.
	pub fn build(self) -> Result<Environment> {
		// The initial runtime has no collective allocation/error protocol.
		if self.distribution != ExecutionMode::Disabled {
			return Err(Error::Unsupported("distributed runtime resources"));
		}
		quest_sys::init_custom_quest_env_modes(
			0,
			self.gpu.native_flag(),
			self.threads.native_flag(),
		)
		.context("initializing environment")?;
		let native = match quest_sys::get_quest_env().context("reading environment") {
			Ok(value) => value,
			Err(error) => {
				// Initialization succeeded, so this builder owns cleanup. A
				// rejected initialization above must never retire another owner.
				quest_sys::finalize_quest_env_on_drop();
				return Err(error);
			}
		};
		Ok(Environment {
			resources: RuntimeResources::new_local(native, self.budget, self.gpu, self.threads),
			steps: Cell::new(0),
		})
	}
}
