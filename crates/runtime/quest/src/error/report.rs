//! Owned diagnostic snapshots emitted from runtime errors.
use super::Error;

impl Error {
	/// Borrow the owned diagnostic attached at a language or structured runtime boundary.
	#[must_use]
	pub fn diagnostic(&self) -> Option<&quest_compile::language::Diagnostic> {
		match self {
			Self::Language(error) => error.diagnostic(),
			Self::StructuredExecution(error) => Some(error.diagnostic()),
			_ => None,
		}
	}

	/// Produce an owned, serializable diagnostic for every facade error.
	#[must_use]
	pub fn report(&self) -> quest_compile::language::Diagnostic {
		use quest_compile::language::{
			Diagnostic, DiagnosticCause, Stage,
			diagnostic::{LanguageFailureKind, ResourceKind, ResourceUsage},
		};
		if let Some(diagnostic) = self.diagnostic() {
			return diagnostic.clone();
		}
		let (stage, cause) = match self {
			Self::QubitCount(_) | Self::Value(_) => (
				Stage::Preparation,
				DiagnosticCause::LanguageFailure {
					kind: LanguageFailureKind::RuntimeValue,
					reason: self.to_string(),
				},
			),
			Self::Index { .. } => (
				Stage::Execution,
				DiagnosticCause::LanguageFailure {
					kind: LanguageFailureKind::RuntimeValue,
					reason: self.to_string(),
				},
			),
			Self::Budget {
				requested,
				available,
			} => (
				Stage::Preparation,
				match (u64::try_from(*requested), u64::try_from(*available)) {
					(Ok(requested), Ok(limit)) => DiagnosticCause::ResourceLimit(ResourceUsage {
						resource: ResourceKind::PreparationBytes,
						requested,
						limit,
					}),
					_ => DiagnosticCause::ResourceOverflow(ResourceKind::PreparationBytes),
				},
			),
			Self::Overflow | Self::Allocation => (
				Stage::Preparation,
				DiagnosticCause::ResourceFailure {
					reason: self.to_string(),
				},
			),
			Self::Unsupported(capability) => (
				Stage::Preparation,
				DiagnosticCause::UnsupportedCapability {
					capability: (*capability).into(),
				},
			),
			Self::ConfigurationChanged
			| Self::RegisterMismatch
			| Self::DeploymentMismatch { .. }
			| Self::Backend { .. }
			| Self::Execution { .. }
			| Self::Rejected(_) => (
				Stage::Execution,
				DiagnosticCause::Lifecycle {
					reason: self.to_string(),
				},
			),
			Self::Circuit(_) => (
				Stage::Preparation,
				DiagnosticCause::LanguageFailure {
					kind: LanguageFailureKind::InvalidIr,
					reason: self.to_string(),
				},
			),
			Self::Language(error) => return error.report(Stage::Preparation),
			Self::StructuredExecution(error) => return error.diagnostic().clone(),
		};
		let mut diagnostic = Diagnostic::new(stage, cause, self.to_string());
		if let Self::Execution {
			instruction,
			completed,
			..
		} = self
		{
			diagnostic.notes.push(format!(
				"instruction {instruction} failed after {completed} completed instructions"
			));
		}
		diagnostic
	}
}
