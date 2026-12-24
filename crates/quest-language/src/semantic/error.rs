//! Semantic admission limits, error kinds, and owned-diagnostic conversion.
use crate::{
	Diagnostic, DiagnosticCause, SourceMap, SourceSpan, Stage,
	diagnostic::{Label, LabelStyle, LanguageFailureKind, ResourceKind, ResourceUsage},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CompileLimits {
	pub nodes: usize,
	pub blocks: usize,
	pub slots: usize,
	pub storage_bytes: usize,
	pub qubits: usize,
	pub call_depth: usize,
}
impl Default for CompileLimits {
	fn default() -> Self {
		Self {
			nodes: 1_000_000,
			blocks: 100_000,
			slots: 100_000,
			storage_bytes: 64 * 1024 * 1024,
			qubits: 1_000_000,
			call_depth: 64,
		}
	}
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
	Type,
	UnknownSymbol,
	DuplicateSymbol,
	DefiniteAssignment,
	ControlFlow,
	Alias,
	Capability,
	Resource,
	InvalidIr,
	Numerical,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SemanticError {
	pub kind: ErrorKind,
	pub span: Option<SourceSpan>,
	pub message: String,
	pub resource: Option<ResourceUsage>,
	pub overflow_resource: Option<ResourceKind>,
}
impl SemanticError {
	pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
		Self {
			kind,
			span: None,
			message: message.into(),
			resource: None,
			overflow_resource: None,
		}
	}
	#[doc(hidden)]
	#[must_use]
	pub fn budget(message: &str) -> Self {
		Self::new(ErrorKind::Resource, message)
	}
	#[doc(hidden)]
	#[must_use]
	pub fn limit(resource: ResourceKind, requested: usize, limit: usize, message: &str) -> Self {
		let mut error = Self::new(ErrorKind::Resource, message);
		match (u64::try_from(requested), u64::try_from(limit)) {
			(Ok(requested), Ok(limit)) => {
				error.resource = Some(ResourceUsage {
					resource,
					requested,
					limit,
				});
			}
			_ => {
				error.overflow_resource = Some(resource);
			}
		}
		error
	}
	pub(crate) const fn at(mut self, span: Option<SourceSpan>) -> Self {
		if self.span.is_none() {
			self.span = span;
		}
		self
	}
	#[doc(hidden)]
	pub fn invalid(message: impl Into<String>) -> Self {
		Self::new(ErrorKind::InvalidIr, message)
	}
	/// Convert this semantic failure into a self-contained diagnostic snapshot.
	#[must_use]
	pub fn into_diagnostic(self, stage: Stage, sources: SourceMap) -> Diagnostic {
		let cause = match self.kind {
			ErrorKind::UnknownSymbol => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::UnknownSymbol,
				reason: self.message.clone(),
			},
			ErrorKind::Numerical => DiagnosticCause::NumericalFailure {
				reason: self.message.clone(),
			},
			ErrorKind::Type => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::Type,
				reason: self.message.clone(),
			},
			ErrorKind::DuplicateSymbol => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::DuplicateSymbol,
				reason: self.message.clone(),
			},
			ErrorKind::DefiniteAssignment => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::DefiniteAssignment,
				reason: self.message.clone(),
			},
			ErrorKind::Alias => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::Alias,
				reason: self.message.clone(),
			},
			ErrorKind::InvalidIr => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::InvalidIr,
				reason: self.message.clone(),
			},
			ErrorKind::ControlFlow => DiagnosticCause::InvalidControlFlow {
				reason: self.message.clone(),
			},
			ErrorKind::Capability => DiagnosticCause::UnsupportedCapability {
				capability: self.message.clone(),
			},
			ErrorKind::Resource => self
				.resource
				.map(DiagnosticCause::ResourceLimit)
				.or_else(|| {
					self.overflow_resource
						.map(DiagnosticCause::ResourceOverflow)
				})
				.unwrap_or_else(|| DiagnosticCause::ResourceFailure {
					reason: self.message.clone(),
				}),
		};
		let mut diagnostic = Diagnostic::new(stage, cause, &self.message);
		diagnostic.occurrence = self.span;
		diagnostic.sources = sources;
		if let Some(span) = self
			.span
			.filter(|span| diagnostic.sources.slice(*span).is_ok())
		{
			diagnostic.labels.push(Label {
				span,
				style: LabelStyle::Primary,
				message: self.message,
			});
		}
		diagnostic
	}
}
