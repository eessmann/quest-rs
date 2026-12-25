//! Outer controls, checked once when they are made.
use crate::qsvt::Result;

/// Outer controls on physical qubits: an apply acts only where the register's bits
/// under `mask` read `value`. Which qubits may carry one is checked by the apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
	mask: usize,
	value: usize,
}
impl Controls {
	/// No outer controls.
	pub const NONE: Self = Self { mask: 0, value: 0 };
	/// # Errors
	/// Rejects a value with a bit outside its mask.
	pub const fn new(mask: usize, value: usize) -> Result<Self> {
		if value & !mask != 0 {
			return Err(crate::qsvt::Error::Runtime(crate::Error::Value(
				"a control value has a bit outside its mask",
			)));
		}
		Ok(Self { mask, value })
	}
	#[must_use]
	pub const fn mask(self) -> usize {
		self.mask
	}
	#[must_use]
	pub const fn value(self) -> usize {
		self.value
	}
	/// These controls, with one more on a qubit they do not use yet.
	pub(in crate::qsvt) const fn also(self, bit: usize, set: bool) -> Self {
		Self {
			mask: self.mask | bit,
			value: self.value | if set { bit } else { 0 },
		}
	}
}
