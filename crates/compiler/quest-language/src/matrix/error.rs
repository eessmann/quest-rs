//! Errors returned by matrix allocation, validation, and channel completeness checks.

#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("invalid finite numerical value")]
	NonFinite,
	#[error("resource budget exceeded: {0}")]
	Budget(&'static str),
	#[error("matrix must be a nonempty square with power-of-two dimension")]
	MatrixShape,
	#[error("matrix dimension mismatch")]
	MatrixDimension,
	#[error("unitarity residual {residual} exceeds tolerance {tolerance}")]
	Unitarity { residual: f64, tolerance: f64 },
	#[error("channel completeness residual {residual} exceeds tolerance {tolerance}")]
	ChannelCompleteness { residual: f64, tolerance: f64 },
}

pub type Result<T> = std::result::Result<T, Error>;
