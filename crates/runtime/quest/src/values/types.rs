//! Validated runtime scalar value types.
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QubitCount(u8);
impl QubitCount {
	/// # Errors
	/// Rejects values outside the supported range of this type.
	pub fn new(value: usize) -> Result<Self> {
		let count = u8::try_from(value).map_err(|_| Error::QubitCount(value))?;
		if count == 0 || u32::from(count) >= usize::BITS.saturating_sub(1) || count >= 63 {
			return Err(Error::QubitCount(value));
		}
		Ok(Self(count))
	}
	#[must_use]
	pub fn get(self) -> usize {
		usize::from(self.0)
	}
	#[must_use]
	pub const fn dimension(self) -> usize {
		1usize << self.0
	}
	pub(crate) fn native(self) -> i32 {
		i32::from(self.0)
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBudget(usize);
impl MemoryBudget {
	#[must_use]
	pub const fn new(bytes: usize) -> Self {
		Self(bytes)
	}
	#[must_use]
	pub const fn bytes(self) -> usize {
		self.0
	}
}
impl Default for MemoryBudget {
	fn default() -> Self {
		Self(512 * 1024 * 1024)
	}
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Probability(f64);
impl Probability {
	/// # Errors
	/// Rejects values outside the supported range of this type.
	pub fn new(value: f64) -> Result<Self> {
		if !value.is_finite() || !(0.0..=1.0).contains(&value) {
			return Err(Error::Value("probability must be finite and in [0,1]"));
		}
		Ok(Self(value))
	}
	#[must_use]
	pub const fn get(self) -> f64 {
		self.0
	}
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
	Zero,
	One,
}
impl Outcome {
	#[must_use]
	pub fn as_bool(self) -> bool {
		self == Self::One
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shots(usize);
impl Shots {
	/// # Errors
	/// Rejects values outside the supported range of this type.
	pub const fn new(value: usize) -> Result<Self> {
		if value == 0 {
			Err(Error::Value("shot count must be positive"))
		} else {
			Ok(Self(value))
		}
	}
	#[must_use]
	pub const fn get(self) -> usize {
		self.0
	}
}
