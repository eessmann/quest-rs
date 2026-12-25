//! Fixed-width classical scalar types and value-conversion errors.

/// An admitted fixed width, including the 64-bit boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8"))]
pub struct Width(u8);
impl TryFrom<u8> for Width {
	type Error = ValueError;
	fn try_from(value: u8) -> Result<Self, Self::Error> {
		Self::new(value)
	}
}
impl Width {
	/// # Errors
	/// Rejects widths outside 1 through 64.
	pub const fn new(width: u8) -> Result<Self, ValueError> {
		if width == 0 || width > 64 {
			Err(ValueError::Width(width))
		} else {
			Ok(Self(width))
		}
	}
	#[must_use]
	pub const fn value(self) -> u8 {
		self.0
	}
	#[must_use]
	pub fn mask(self) -> u64 {
		u64::MAX
			.checked_shr(64u32.saturating_sub(u32::from(self.0)))
			.unwrap_or(0)
	}
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FloatWidth {
	F32,
	F64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ScalarType {
	Bool,
	Bit(Width),
	Int(Width),
	Uint(Width),
	Angle(Width),
	Float(FloatWidth),
}
impl ScalarType {
	#[must_use]
	pub const fn width(self) -> Option<Width> {
		match self {
			Self::Bit(w) | Self::Int(w) | Self::Uint(w) | Self::Angle(w) => Some(w),
			Self::Bool | Self::Float(_) => None,
		}
	}
	#[must_use]
	pub const fn storage_bytes(self) -> usize {
		match self {
			Self::Bool => 1,
			Self::Float(FloatWidth::F32) => 4,
			_ => 8,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValueError {
	#[error("unsupported scalar width {0}; expected 1..=64")]
	Width(u8),
	#[error("scalar operation requires compatible types")]
	Type,
	#[error("scalar arithmetic overflow")]
	Overflow,
	#[error("division by zero")]
	DivisionByZero,
	#[error("nonfinite floating value")]
	NonFinite,
	#[error("invalid numeric literal {0}")]
	Literal(String),
	#[error("index {index} is outside a collection of length {length}")]
	Index { index: i128, length: usize },
	#[error("unsupported classical function {0}")]
	Function(String),
}
