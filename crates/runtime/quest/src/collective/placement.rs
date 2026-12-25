//! Where ranks sit on nodes, on either adapter.
use crate::{Error, MemoryBudget, Result};

/// Where ranks sit on nodes: set once on the builder, read by every operation that
/// admits node-wide memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodePlacement {
	/// Ranks sharing one node's memory. `usize::MAX` means every rank of the
	/// communicator shares one node.
	pub ranks_per_node: usize,
	/// The memory one node may hold for the ranks placed on it.
	pub node_budget: MemoryBudget,
}
impl Default for NodePlacement {
	fn default() -> Self {
		Self {
			ranks_per_node: usize::MAX,
			node_budget: MemoryBudget::new(usize::MAX),
		}
	}
}
impl NodePlacement {
	/// Ranks per node, capped at the communicator size.
	#[must_use]
	pub const fn ranks_per_node(&self, ranks: usize) -> usize {
		if self.ranks_per_node < ranks {
			self.ranks_per_node
		} else {
			ranks
		}
	}
	/// The most loaded rank's peak, times the ranks sharing a node, must fit the node.
	/// An unbounded node budget admits every peak.
	///
	/// # Errors
	/// A node budget overrun, or overflow.
	pub fn admit_node_peak(&self, maximum_rank_peak: usize, ranks: usize) -> Result<()> {
		if self.node_budget.bytes() == usize::MAX {
			return Ok(());
		}
		let requested = maximum_rank_peak
			.checked_mul(self.ranks_per_node(ranks))
			.ok_or(Error::Overflow)?;
		if requested > self.node_budget.bytes() {
			return Err(Error::Budget {
				requested,
				available: self.node_budget.bytes(),
			});
		}
		Ok(())
	}
}
