//! The running charge for the resources requested during one preparation.

use crate::{Error, Result};

/// The closed set of resource kinds. Pools are typed, so dispatch never downcasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
pub(in crate::preparation) enum Kind {
	/// One private allocation per distinct action.
	GateDecomposition,
	/// The gate index lives only through preparation admission.
	GateLookup,
	/// Count signed descriptors. Charge their native pairs on first use only.
	MatrixVariant,
	/// Matrix and channel indexes and requests live until uploads are built.
	NativeLookup,
	/// Row-major transfers live until native materialization.
	NativeUpload,
	/// A native Kraus map, deduplicated by the channel's identity.
	KrausChannel,
	/// The owner's one native reset map.
	ResetMap,
	/// Shared oracle bodies with every control profile they are reached under.
	OracleBodies,
	/// Control and target buffers, oracle frames and retained run bits.
	Scratch,
	/// IR, source and provenance bytes, and per-instruction slots.
	Fixed, // Last discriminant sizes the inline ledger.
}
impl Kind {
	#[expect(
		clippy::as_conversions,
		reason = "Kind has a usize representation with contiguous discriminants"
	)]
	const fn index(self) -> usize {
		self as usize
	}
}
/// What one kind was charged: its deduplicated count and its bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Entry {
	pub(super) count: usize,
	pub(super) bytes: usize,
}
/// Even a zero-byte charge must fit an empty allowance. Keep the closed
/// set of counters inline so recording a charge never allocates.
#[derive(Clone, Debug, Default)]
pub(super) struct Estimate {
	kinds: [Entry; Kind::Fixed.index() + 1],
}
#[expect(
	clippy::indexing_slicing,
	reason = "One inline slot per Kind discriminant, through Fixed inclusive"
)]
impl Estimate {
	pub(super) const fn kind(&self, kind: Kind) -> Entry {
		self.kinds[kind.index()]
	}
	const fn entry(&mut self, kind: Kind) -> &mut Entry {
		&mut self.kinds[kind.index()]
	}
	pub(super) fn release(&mut self, kind: Kind) -> Entry {
		std::mem::take(self.entry(kind))
	}
	pub(super) fn total(&self) -> Result<usize> {
		self.kinds
			.iter()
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
		let entry = self.estimate.entry(kind);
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
