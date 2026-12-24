//! Structured interpreter failure paired with its diagnostic snapshot.
use super::Error;
use std::ops::Deref;

/// A typed interpreter failure paired with its immutable diagnostic snapshot.
#[derive(Debug, thiserror::Error)]
#[error("{runtime}")]
pub struct StructuredExecutionError {
	runtime: Box<quest_compile::language::vm::RuntimeError<Error>>,
	diagnostic: Box<quest_compile::language::Diagnostic>,
}
impl StructuredExecutionError {
	pub(crate) fn new(
		runtime: quest_compile::language::vm::RuntimeError<Error>,
		diagnostic: quest_compile::language::Diagnostic,
	) -> Self {
		Self {
			runtime: Box::new(runtime),
			diagnostic: Box::new(diagnostic),
		}
	}
	#[must_use]
	pub const fn runtime(&self) -> &quest_compile::language::vm::RuntimeError<Error> {
		&self.runtime
	}
	#[must_use]
	pub const fn diagnostic(&self) -> &quest_compile::language::Diagnostic {
		&self.diagnostic
	}
}
impl Deref for StructuredExecutionError {
	type Target = quest_compile::language::vm::RuntimeError<Error>;
	fn deref(&self) -> &Self::Target {
		&self.runtime
	}
}
