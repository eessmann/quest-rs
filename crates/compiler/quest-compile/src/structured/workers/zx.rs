//! Exact structured SSA window optimization via the optional ZX worker.
use super::super::{Program, Verified};
use super::common::{StructuredWorkerError, StructuredZxReport};
use crate::optimizer::Client;
use quest_math::Limits;

type Result<T> = std::result::Result<T, StructuredWorkerError>;

#[cfg(feature = "workers")]
impl Program<Verified> {
	/// Request exactly checked ZX candidates for static Clifford+T windows.
	/// Effects, calls, dynamic operands and parameters stop a window. Failed,
	/// unsupported or unprofitable candidates keep all original instructions.
	/// # Errors
	/// Rejects bounded edit resource exhaustion or failed final SSA verification.
	pub fn optimize_zx(
		self,
		client: &Client,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, StructuredZxReport)> {
		let captures = self.state.captures.clone();
		self.transform_ssa(|verified| {
			super::linear::optimize_zx(verified, &captures, client, seed, limits)
		})
		.map(|(mut program, report)| {
			if report.claim().kind() != crate::PassClaim::Unchanged
				&& let Ok(step) = crate::PortableScopedClaim::from_scoped(*report.claim())
			{
				let _ = program.state.provenance.advance(step, None);
			}
			(program, report)
		})
	}
}
