//! Regions and backend requirements.
use super::{BlockId, OracleId, RegionId, SlotId, Type};
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Region {
	pub id: RegionId,
	pub name: String,
	pub entry: BlockId,
	pub parameters: Vec<SlotId>,
	pub result: Type,
	pub gate: bool,
	pub oracle: Option<OracleId>,
	/// True only for target-fused synthetic oracle regions inside a target publication.
	/// Portable verification and artifact loading reject `terminal_fused == true`.
	#[cfg_attr(feature = "serde", serde(default))]
	pub terminal_fused: bool,
}
/// Optional backend operations used by the entry region or its transitive callees.
/// Both arms of a branch contribute regardless of the inputs to a particular run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendRequirements {
	pub(in crate::ssa) payload: bool,
	pub(in crate::ssa) oracle: bool,
}
impl BackendRequirements {
	#[must_use]
	pub const fn payload(self) -> bool {
		self.payload
	}
	#[must_use]
	pub const fn oracle(self) -> bool {
		self.oracle
	}
}
