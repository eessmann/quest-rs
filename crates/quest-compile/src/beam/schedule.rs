//! Per-parent bounded worker cursors for deterministic round-robin sweeps.
use crate::{Error, Result};

/// Bounded cursor for one window-scanning worker mode on a single parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModeCursor {
	Active { offset: usize },
	Retired,
}

impl ModeCursor {
	pub(super) const fn new(active: bool, len: usize) -> Self {
		if active && len > 0 {
			Self::Active { offset: 0 }
		} else {
			Self::Retired
		}
	}

	pub(super) const fn is_active(self) -> bool {
		matches!(self, Self::Active { .. })
	}

	/// Strictly advance past the processed window or retire once at/past `len`.
	pub(super) fn advance(&mut self, previous_offset: usize, end: usize, len: usize) -> Result<()> {
		let minimum_next = previous_offset
			.checked_add(1)
			.ok_or(Error::Budget("beam worker offset"))?;
		let next = end.max(minimum_next);
		*self = if next >= len {
			Self::Retired
		} else {
			Self::Active { offset: next }
		};
		Ok(())
	}

	pub(super) const fn offset(self) -> Option<usize> {
		match self {
			Self::Active { offset } => Some(offset),
			Self::Retired => None,
		}
	}
}

/// Stable per-parent state for rotating worker families across repeated sweeps.
/// Ordinary and expanded ZX share one turn per sweep, with ordinary windows first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ParentWorkerState {
	pub(super) parent: usize,
	pub(super) len: usize,
	pub(super) zx_ordinary: ModeCursor,
	pub(super) zx_expanded: ModeCursor,
	pub(super) exact_mitm: ModeCursor,
	pub(super) rotation_active: bool,
	pub(super) approx_mitm: ModeCursor,
}

impl ParentWorkerState {
	pub(super) const fn has_active_mode(&self) -> bool {
		self.zx_ordinary.is_active()
			|| self.zx_expanded.is_active()
			|| self.exact_mitm.is_active()
			|| self.rotation_active
			|| self.approx_mitm.is_active()
	}

	pub(super) const fn snapshot(
		&self,
	) -> (
		Option<usize>,
		Option<usize>,
		Option<usize>,
		bool,
		Option<usize>,
	) {
		(
			self.zx_ordinary.offset(),
			self.zx_expanded.offset(),
			self.exact_mitm.offset(),
			self.rotation_active,
			self.approx_mitm.offset(),
		)
	}
}
