//! Actual register representation and placement shared by both objectives.
use crate::{Error, Result};

/// The register's actual native representation, sampled after allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentKind {
	StateVector,
	DensityMatrix,
}

/// A version-independent immutable copy of the actual register deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeploymentSnapshot {
	kind: DeploymentKind,
	width: usize,
	gpu: bool,
	distributed: bool,
	multithreaded: bool,
	rank: usize,
	nodes: usize,
	local_amplitudes: u64,
}
impl DeploymentSnapshot {
	/// # Errors
	/// Rejects impossible rank, width, or local-amplitude metadata.
	#[expect(
		clippy::too_many_arguments,
		reason = "A register snapshot must record all native deployment facts together"
	)]
	pub fn new(
		kind: DeploymentKind,
		width: usize,
		gpu: bool,
		distributed: bool,
		multithreaded: bool,
		rank: usize,
		nodes: usize,
		local_amplitudes: u64,
	) -> Result<Self> {
		if width == 0
			|| nodes == 0
			|| rank >= nodes
			|| local_amplitudes == 0
			|| (!distributed && (nodes != 1 || rank != 0))
		{
			return Err(Error::Budget("register deployment"));
		}
		let state_bits = match kind {
			DeploymentKind::StateVector => width,
			DeploymentKind::DensityMatrix => match width.checked_mul(2) {
				Some(bits) => bits,
				None => return Err(Error::Budget("register deployment")),
			},
		};
		// QuEST counts amplitudes with signed 64-bit indices. A rank
		// partition is limited by physical qubits even for a density matrix.
		if state_bits >= 63 {
			return Err(Error::Budget("register deployment"));
		}
		let total = 1u64 << state_bits;
		let node_count_u64 =
			u64::try_from(nodes).map_err(|_| Error::Budget("register deployment"))?;
		let Some(distributed_total) = local_amplitudes.checked_mul(node_count_u64) else {
			return Err(Error::Budget("register deployment"));
		};
		if distributed_total != total || node_count_u64 > (1u64 << width) {
			return Err(Error::Budget("register deployment"));
		}
		Ok(Self {
			kind,
			width,
			gpu,
			distributed,
			multithreaded,
			rank,
			nodes,
			local_amplitudes,
		})
	}
	#[must_use]
	pub const fn kind(self) -> DeploymentKind {
		self.kind
	}
	#[must_use]
	pub const fn width(self) -> usize {
		self.width
	}
	#[must_use]
	pub const fn gpu(self) -> bool {
		self.gpu
	}
	#[must_use]
	pub const fn distributed(self) -> bool {
		self.distributed
	}
	#[must_use]
	pub const fn multithreaded(self) -> bool {
		self.multithreaded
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
	pub const fn local_amplitudes(self) -> u64 {
		self.local_amplitudes
	}
}
