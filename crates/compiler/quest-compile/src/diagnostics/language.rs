//! Language-stage errors and uniform diagnostic conversion.
use quest_language::{SourceMap, semantic, syntax};
use std::sync::Arc;

#[derive(Debug, Clone, thiserror::Error)]
pub enum LanguageError {
	#[error(transparent)]
	Circuit(Arc<crate::Error>),
	#[error(transparent)]
	Parse(#[from] syntax::ParseError),
	#[error(transparent)]
	Semantic(#[from] semantic::SemanticError),
	#[error(transparent)]
	Source(#[from] quest_language::SourceError),
	#[error(transparent)]
	Value(#[from] quest_language::classical::ValueError),
	#[error(transparent)]
	Diagnostic(#[from] Box<quest_language::Diagnostic>),
	#[error("capture {index} is missing or has an incompatible type")]
	Capture { index: usize },
	#[error("structured compilation budget exceeded: {0}")]
	Budget(&'static str),
	#[error("structured compilation does not support {0}")]
	Unsupported(&'static str),
}
impl From<crate::Error> for LanguageError {
	fn from(error: crate::Error) -> Self {
		Self::Circuit(Arc::new(error))
	}
}
impl From<quest_language::angle::Error> for LanguageError {
	fn from(error: quest_language::angle::Error) -> Self {
		Self::from(crate::Error::from(error))
	}
}
impl From<quest_language::matrix::Error> for LanguageError {
	fn from(error: quest_language::matrix::Error) -> Self {
		Self::from(crate::Error::from(error))
	}
}
impl LanguageError {
	/// Borrow an already-owned frontend diagnostic, when this error carries one.
	#[must_use]
	pub fn diagnostic(&self) -> Option<&quest_language::Diagnostic> {
		if let Self::Diagnostic(diagnostic) = self {
			Some(diagnostic)
		} else {
			None
		}
	}

	/// Produce an owned diagnostic for callers that need a uniform reporting value.
	#[must_use]
	pub fn report(&self, stage: quest_language::Stage) -> quest_language::Diagnostic {
		self.clone()
			.into_diagnostic(stage, quest_language::SourceMap::default())
	}

	/// Convert every language-stage error into a self-contained diagnostic.
	#[must_use]
	pub fn into_diagnostic(
		self,
		stage: quest_language::Stage,
		sources: SourceMap,
	) -> quest_language::Diagnostic {
		match self {
			Self::Circuit(error) => language_failure(
				stage,
				sources,
				quest_language::diagnostic::LanguageFailureKind::RuntimeValue,
				error.to_string(),
			),
			Self::Parse(error) => error.into_diagnostic(stage, sources),
			Self::Semantic(error) => error.into_diagnostic(stage, sources),
			Self::Diagnostic(diagnostic) => *diagnostic,
			Self::Source(error) => {
				let mut diagnostic = quest_language::Diagnostic::new(
					stage,
					quest_language::DiagnosticCause::InvalidSource(error),
					error.to_string(),
				);
				diagnostic.sources = sources;
				diagnostic
			}
			Self::Value(error) => language_failure(
				stage,
				sources,
				quest_language::diagnostic::LanguageFailureKind::RuntimeValue,
				error.to_string(),
			),
			Self::Capture { index } => language_failure(
				stage,
				sources,
				quest_language::diagnostic::LanguageFailureKind::RuntimeCapture,
				format!("capture {index} is missing or has an incompatible type"),
			),
			Self::Budget(resource) => {
				let mut diagnostic = quest_language::Diagnostic::new(
					stage,
					quest_language::DiagnosticCause::ResourceFailure {
						reason: resource.into(),
					},
					format!("structured compilation budget exceeded: {resource}"),
				);
				diagnostic.sources = sources;
				diagnostic
			}
			Self::Unsupported(capability) => {
				let mut diagnostic = quest_language::Diagnostic::new(
					stage,
					quest_language::DiagnosticCause::UnsupportedCapability {
						capability: capability.into(),
					},
					format!("structured compilation does not support {capability}"),
				);
				diagnostic.sources = sources;
				diagnostic
			}
		}
	}
}
#[expect(
	clippy::redundant_pub_crate,
	reason = "Internal helper shared only with lowered stage diagnostics"
)]
pub(crate) fn language_failure(
	stage: quest_language::Stage,
	sources: SourceMap,
	kind: quest_language::diagnostic::LanguageFailureKind,
	reason: String,
) -> quest_language::Diagnostic {
	let mut diagnostic = quest_language::Diagnostic::new(
		stage,
		quest_language::DiagnosticCause::LanguageFailure {
			kind,
			reason: reason.clone(),
		},
		reason,
	);
	diagnostic.sources = sources;
	diagnostic
}
