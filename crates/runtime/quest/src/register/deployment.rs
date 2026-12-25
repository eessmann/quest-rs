//! Immutable native register deployment snapshot and compiler conversion.
use crate::{Error, Result};

/// Immutable deployment of one successfully allocated native register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "Native deployment exposes four independent hardware/mode flags"
)]
pub struct RegisterDeployment {
	density: bool,
	gpu: bool,
	distributed: bool,
	multithreaded: bool,
	width: usize,
	rank: usize,
	nodes: usize,
	local_amplitudes: usize,
	host_array_bytes: usize,
	device_array_bytes: usize,
}
impl RegisterDeployment {
	pub(super) fn from_native(
		raw: quest_sys::QuestRegisterDeployment,
		density: bool,
		width: usize,
	) -> Result<Self> {
		let flag = |value| match value {
			0 => Ok(false),
			1 => Ok(true),
			_ => Err(Error::Value("invalid native register deployment")),
		};
		let actual_density = flag(raw.is_density_matrix)?;
		let gpu = flag(raw.is_gpu_accelerated)?;
		let distributed = flag(raw.is_distributed)?;
		let multithreaded = flag(raw.is_multithreaded)?;
		let actual_width = usize::try_from(raw.num_qubits)
			.map_err(|_| Error::Value("invalid native register width"))?;
		let rank =
			usize::try_from(raw.rank).map_err(|_| Error::Value("invalid native register rank"))?;
		let nodes = usize::try_from(raw.num_nodes)
			.map_err(|_| Error::Value("invalid native node count"))?;
		let local_amplitudes = usize::try_from(raw.num_amps_per_node)
			.map_err(|_| Error::Value("invalid native local amplitude count"))?;
		let host_array_bytes =
			usize::try_from(raw.host_array_bytes).map_err(|_| Error::Overflow)?;
		let device_array_bytes =
			usize::try_from(raw.device_array_bytes).map_err(|_| Error::Overflow)?;
		if actual_density != density
			|| actual_width != width
			|| nodes == 0
			|| rank >= nodes
			|| local_amplitudes == 0
			|| (!distributed && (nodes != 1 || rank != 0))
		{
			return Err(Error::Value("inconsistent native register deployment"));
		}
		Ok(Self {
			density,
			gpu,
			distributed,
			multithreaded,
			width,
			rank,
			nodes,
			local_amplitudes,
			host_array_bytes,
			device_array_bytes,
		})
	}
	#[must_use]
	pub const fn is_density_matrix(self) -> bool {
		self.density
	}
	#[must_use]
	pub const fn is_gpu_accelerated(self) -> bool {
		self.gpu
	}
	#[must_use]
	pub const fn is_distributed(self) -> bool {
		self.distributed
	}
	#[must_use]
	pub const fn is_multithreaded(self) -> bool {
		self.multithreaded
	}
	#[must_use]
	pub const fn width(self) -> usize {
		self.width
	}
	#[must_use]
	pub const fn rank(self) -> usize {
		self.rank
	}
	#[must_use]
	pub const fn nodes(self) -> usize {
		self.nodes
	}
	#[must_use]
	pub const fn local_amplitudes(self) -> usize {
		self.local_amplitudes
	}
	/// Payload of the allocated native CPU amplitude and communication arrays.
	/// This excludes allocator padding, native object metadata, temporary operation
	/// workspace, MPI internals and OpenMP stacks. It is not process memory usage
	/// or the conservative runtime reservation.
	#[must_use]
	pub const fn host_array_bytes(self) -> usize {
		self.host_array_bytes
	}
	/// Payload of allocated native GPU amplitude and communication arrays.
	/// Excludes device allocator overhead and temporary operation workspace.
	#[must_use]
	pub const fn device_array_bytes(self) -> usize {
		self.device_array_bytes
	}
	/// Copy this actual native deployment into the compiler's validated target.
	/// # Errors
	/// Rejects a local amplitude count that cannot fit the compiler DTO.
	pub fn compiler_snapshot(self) -> Result<quest_compile::DeploymentSnapshot> {
		let kind = if self.density {
			quest_compile::DeploymentKind::DensityMatrix
		} else {
			quest_compile::DeploymentKind::StateVector
		};
		Ok(quest_compile::DeploymentSnapshot::new(
			kind,
			self.width,
			self.gpu,
			self.distributed,
			self.multithreaded,
			self.rank,
			self.nodes,
			u64::try_from(self.local_amplitudes).map_err(|_| Error::Overflow)?,
		)?)
	}
	/// Construct a single-execution default `OptimizationTarget` for this deployment.
	/// # Errors
	/// Rejects a local amplitude count that cannot fit the compiler DTO.
	pub fn default_target(self) -> Result<quest_compile::OptimizationTarget> {
		Ok(quest_compile::OptimizationTarget::once(
			self.compiler_snapshot()?,
			quest_compile::CostProfile::default(),
		)?)
	}
	/// Construct an `OptimizationTarget` with explicit execution count and cost profile.
	/// # Errors
	/// Rejects invalid execution counts or unrepresentable local amplitude counts.
	pub fn target(
		self,
		expected_executions: u64,
		profile: quest_compile::CostProfile,
	) -> Result<quest_compile::OptimizationTarget> {
		Ok(quest_compile::OptimizationTarget::new(
			self.compiler_snapshot()?,
			quest_compile::RBig::from(expected_executions),
			profile,
		)?)
	}
	#[cfg(test)]
	pub(crate) const fn synthetic(width: usize, density: bool, gpu: bool) -> Self {
		let total = 1usize << width;
		let local_amplitudes = if density {
			total.saturating_mul(total)
		} else {
			total
		};
		Self {
			density,
			gpu,
			distributed: false,
			multithreaded: false,
			width,
			rank: 0,
			nodes: 1,
			local_amplitudes,
			host_array_bytes: 0,
			device_array_bytes: 0,
		}
	}
}
