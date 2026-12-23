//! The running charge for the resources requested during one preparation.

use crate::{Error, Result};
use std::collections::BTreeMap;

/// The closed set of resource kinds. Pools are typed, so dispatch never downcasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::preparation) enum Kind {
	/// One private allocation per distinct action.
	GateDecomposition,
	/// The gate index lives only through preparation admission.
	GateLookup,
	/// Count signed descriptors. Charge their native pairs on first use only.
	MatrixVariant,
	/// The two matrix indexes and requests live until uploads are built.
	MatrixLookup,
	/// Both row-major transfers live until native materialization.
	MatrixUpload,
	/// A native Kraus map, deduplicated by the channel's identity.
	KrausChannel,
	/// The owner's one native reset map.
	ResetMap,
	/// Shared oracle bodies with every control profile they are reached under.
	OracleBodies,
	/// Control and target buffers, oracle frames and retained run bits.
	Scratch,
	/// IR, source and provenance bytes, and per-instruction slots.
	Fixed,
}
/// What one kind was charged: its deduplicated count and its bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Entry {
	pub(super) count: usize,
	pub(super) bytes: usize,
}
/// Every charge so far, by kind.
#[derive(Clone, Debug, Default)]
pub(super) struct Estimate {
	pub(super) kinds: BTreeMap<Kind, Entry>,
}
impl Estimate {
	pub(super) fn kind(&self, kind: Kind) -> Entry {
		self.kinds.get(&kind).copied().unwrap_or_default()
	}
	pub(super) fn total(&self) -> Result<usize> {
		self.kinds
			.values()
			.try_fold(0_usize, |sum, entry| sum.checked_add(entry.bytes))
			.ok_or(Error::Overflow)
	}
}
/// The running charge against one snapshot's available bytes.
#[derive(Debug)]
pub(in crate::preparation) struct Budget {
	available: usize,
	pub(super) estimate: Estimate,
}
impl Budget {
	pub(in crate::preparation) fn new(available: usize) -> Self {
		Self {
			available,
			estimate: Estimate::default(),
		}
	}
	/// Charge before allocating. A charge past `available` is preparation's budget error.
	pub(in crate::preparation) fn charge(
		&mut self,
		kind: Kind,
		count: usize,
		bytes: usize,
	) -> Result<()> {
		let total = self.total_with(bytes)?;
		let entry = self.estimate.kinds.entry(kind).or_default();
		*entry = Entry {
			count: entry.count.checked_add(count).ok_or(Error::Overflow)?,
			bytes: entry.bytes.checked_add(bytes).ok_or(Error::Overflow)?,
		};
		debug_assert_eq!(self.estimate.total().ok(), Some(total));
		Ok(())
	}
	/// Check that `bytes` more would fit, without charging them: temporary storage.
	pub(in crate::preparation) fn total_with(&self, bytes: usize) -> Result<usize> {
		let total = self
			.estimate
			.total()?
			.checked_add(bytes)
			.ok_or(Error::Overflow)?;
		if total > self.available {
			return Err(Error::Budget {
				requested: total,
				available: self.available,
			});
		}
		Ok(total)
	}
	pub(in crate::preparation) fn remaining(&self) -> Result<usize> {
		Ok(self.available.saturating_sub(self.estimate.total()?))
	}
}
