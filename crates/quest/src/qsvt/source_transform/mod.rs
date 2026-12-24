//! One executor for native QSVT transforms, over any prepared source on CPU or MPI.
//!
//! A [`PreparedSourceTransform`] owns a [`PreparedSource`] and a phase schedule bound to
//! it. Every apply is one collective step (on a plain [`Environment`](crate::Environment), the
//! single-process one): it admits the whole schedule first, then runs the whole
//! schedule as the step's native effect. So an apply either rejects on every rank with
//! the register unchanged, or completes; under MPI nothing can return an error after
//! the register has changed.
//!
//! The schedule is walked on demand. No matrix, circuit or global state is formed, and
//! every failure amplitude, workspace sector and spectator qubit is preserved.
mod controls;
mod envelope;
mod layout;
pub(super) mod part;
mod telemetry;
mod transform;

pub use controls::Controls;
pub use envelope::{ExecutionEnvelope, ExecutionLimits};
pub use telemetry::{RoutingStatistics, RoutingTelemetry};
pub use transform::{PreparedSourceTransform, TransformAdmission};

use super::Result;
use crate::QubitCount;
use crate::preparation::Retained;
use part::{Part, PartRegister};
use quest_qsvt::replay::{EncodingDescriptor, TransformSchedule};

/// A prepared owner that applies one block encoding's oracle, or its adjoint, for a
/// transform to query or on its own.
///
/// Sealed: a composite trusts its source's execution envelope, so only `quest` makes
/// sources. They are the matching unitary, on CPU
/// ([`PreparedMatching`](super::matching::PreparedMatching)) and over MPI, and the weighted sum of matchings
/// ([`PreparedMatchingLcu`](super::matching_lcu::PreparedMatchingLcu)) on either.
pub trait PreparedSource<'env>: Part<'env> {
	/// The width of the registers this source runs on.
	fn num_qubits(&self) -> QubitCount;
	/// The physical qubit of each logical source qubit, in descriptor order.
	fn targets(&self) -> &[usize];
	/// The contract of the prepared unitary, which a schedule must match exactly.
	fn descriptor(&self) -> &EncodingDescriptor;
	/// The ledger's charge for this owner and its parts, native scratch included.
	///
	/// # Errors
	/// Overflow.
	fn retained_bytes(&self) -> Result<usize>;
	/// What a standalone [`Self::apply`] may use: one collective step that changes
	/// nothing.
	///
	/// # Errors
	/// A rejection: a register of another environment or width (`RegisterMismatch`),
	/// controls on an active qubit, a limit this source was prepared with, the memory or
	/// node budget, or calls that differ between ranks.
	fn admit<'r>(
		&self,
		register: &SourceRegister<'r, 'env, Self>,
		adjoint: bool,
		controls: Controls,
	) -> Result<ExecutionEnvelope>
	where
		Self::Context: 'r,
	{
		part::admit(self, register, adjoint, controls)
	}
	/// Apply the whole unitary or its adjoint where the outer controls hold: one
	/// collective step, which admits first.
	///
	/// # Errors
	/// A rejection, as for [`Self::admit`], with the register unchanged. On a single
	/// process also a native failure, which leaves the register unspecified; under MPI
	/// that is a job abort.
	fn apply<'r>(
		&mut self,
		register: &mut SourceRegister<'r, 'env, Self>,
		adjoint: bool,
		controls: Controls,
	) -> Result<Applied>
	where
		Self::Context: 'r,
	{
		part::apply(self, register, adjoint, controls)
	}
}
/// The state-vector register a source runs on: a `Register` or a `CollectiveRegister`.
pub type SourceRegister<'r, 'env, S> = PartRegister<'r, 'env, S>;

/// A completed apply: what it was admitted to use, and what its routing did.
#[derive(Clone, Copy, Debug)]
pub struct Applied {
	pub envelope: ExecutionEnvelope,
	pub telemetry: RoutingTelemetry,
}

/// What a transform may be prepared for, and what one apply of it may use.
///
/// Steps, queries and preparation work follow from the degree, the width and the rank
/// count, so the degree is the only preparation limit besides the memory budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransformLimits {
	pub max_degree: usize,
	pub execution: ExecutionLimits,
}
impl Default for TransformLimits {
	fn default() -> Self {
		Self {
			max_degree: 1_000_000,
			execution: ExecutionLimits::default(),
		}
	}
}

impl Retained for TransformSchedule {
	fn retained_bytes(&self) -> crate::Result<usize> {
		self.retained_bytes().map_err(|_| crate::Error::Overflow)
	}
}

/// The fixed arithmetic of adding one part's telemetry to its parent's.
pub(super) fn rollup(ranks: usize) -> Result<ExecutionEnvelope> {
	Ok(ExecutionEnvelope::on_every_rank(128, 0, ranks).ok_or(crate::Error::Overflow)?)
}
