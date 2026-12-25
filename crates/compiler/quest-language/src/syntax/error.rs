//! Parse limits, parse errors, and owned-diagnostic conversion.
use crate::{
	Diagnostic, DiagnosticCause, SourceMap, SourceSpan, Stage,
	diagnostic::{Label, LabelStyle, LanguageFailureKind, ResourceKind, ResourceUsage},
};

/// Limits checked before parsing a source or expanding recursive syntax.
#[derive(Debug, Clone, Copy)]
pub struct ParseLimits {
	pub source_bytes: usize,
	pub tokens: usize,
	pub nesting: usize,
}
impl Default for ParseLimits {
	fn default() -> Self {
		Self {
			source_bytes: 4_194_304,
			tokens: 1_000_000,
			nesting: 256,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ParseError {
	pub resource: Option<ResourceUsage>,
	pub kind: ParseErrorKind,
	pub span: Option<SourceSpan>,
	pub message: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
	Syntax,
	Capability,
	Budget,
}
impl ParseError {
	/// Convert this parser failure into a self-contained diagnostic snapshot.
	#[must_use]
	pub fn into_diagnostic(self, stage: Stage, sources: SourceMap) -> Diagnostic {
		let cause = match self.kind {
			ParseErrorKind::Syntax => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::Syntax,
				reason: self.message.clone(),
			},
			ParseErrorKind::Capability => DiagnosticCause::UnsupportedCapability {
				capability: self.message.clone(),
			},
			ParseErrorKind::Budget => self.resource.map_or_else(
				|| DiagnosticCause::ResourceFailure {
					reason: self.message.clone(),
				},
				DiagnosticCause::ResourceLimit,
			),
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

	pub(super) fn syntax(span: Option<SourceSpan>, message: impl Into<String>) -> Self {
		Self {
			resource: None,
			kind: ParseErrorKind::Syntax,
			span,
			message: message.into(),
		}
	}
	pub(super) fn budget_limit(
		message: &str,
		resource: ResourceKind,
		requested: usize,
		limit: usize,
	) -> Self {
		let mut error = Self::budget(message);
		if let (Ok(requested), Ok(limit)) = (u64::try_from(requested), u64::try_from(limit)) {
			error.resource = Some(ResourceUsage {
				resource,
				requested,
				limit,
			});
		}
		error
	}
	pub(super) fn budget(message: &str) -> Self {
		Self {
			resource: None,
			kind: ParseErrorKind::Budget,
			span: None,
			message: message.into(),
		}
	}
}
