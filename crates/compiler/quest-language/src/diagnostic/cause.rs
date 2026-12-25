//! Diagnostic causes and their stable `QL0001`–`QL0011` code mapping.
use super::{DiagnosticCode, ResourceKind, ResourceUsage};
use crate::SourceError;

/// Error categories whose source error does not carry more specific structured fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LanguageFailureKind {
	Syntax,
	UnknownSymbol,
	Type,
	DuplicateSymbol,
	DefiniteAssignment,
	Alias,
	InvalidIr,
	RuntimeValue,
	RuntimeInput,
	RuntimeCapture,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiagnosticCause {
	Syntax {
		expected: Vec<String>,
		found: Option<String>,
	},
	UnknownSymbol {
		name: String,
	},
	TypeMismatch {
		expected: String,
		found: String,
	},
	ArityMismatch {
		expected: u64,
		found: u64,
	},
	ResourceLimit(ResourceUsage),
	ResourceOverflow(ResourceKind),
	ResourceFailure {
		reason: String,
	},
	UnsupportedCapability {
		capability: String,
	},
	InvalidControlFlow {
		reason: String,
	},
	InvalidSource(SourceError),
	NumericalFailure {
		reason: String,
	},
	Lifecycle {
		reason: String,
	},
	IncludeFailure {
		include: String,
		reason: String,
	},
	LanguageFailure {
		kind: LanguageFailureKind,
		reason: String,
	},
}
impl DiagnosticCause {
	#[must_use]
	pub const fn code(&self) -> DiagnosticCode {
		match self {
			Self::Syntax { .. } => DiagnosticCode::Syntax,
			Self::UnknownSymbol { .. } => DiagnosticCode::UnknownSymbol,
			Self::TypeMismatch { .. } => DiagnosticCode::TypeMismatch,
			Self::ArityMismatch { .. } => DiagnosticCode::ArityMismatch,
			Self::ResourceLimit(_) | Self::ResourceOverflow(_) | Self::ResourceFailure { .. } => {
				DiagnosticCode::ResourceLimit
			}
			Self::UnsupportedCapability { .. } => DiagnosticCode::UnsupportedCapability,
			Self::InvalidControlFlow { .. } => DiagnosticCode::InvalidControlFlow,
			Self::InvalidSource(_) => DiagnosticCode::InvalidSource,
			Self::NumericalFailure { .. } => DiagnosticCode::NumericalFailure,
			Self::Lifecycle { .. } => DiagnosticCode::Lifecycle,
			Self::IncludeFailure { .. } => DiagnosticCode::IncludeFailure,
			Self::LanguageFailure { kind, .. } => match kind {
				LanguageFailureKind::Syntax => DiagnosticCode::Syntax,
				LanguageFailureKind::UnknownSymbol => DiagnosticCode::UnknownSymbol,
				LanguageFailureKind::Type
				| LanguageFailureKind::DuplicateSymbol
				| LanguageFailureKind::DefiniteAssignment
				| LanguageFailureKind::Alias
				| LanguageFailureKind::RuntimeValue
				| LanguageFailureKind::RuntimeInput
				| LanguageFailureKind::RuntimeCapture => DiagnosticCode::TypeMismatch,
				LanguageFailureKind::InvalidIr => DiagnosticCode::InvalidControlFlow,
			},
		}
	}
}
