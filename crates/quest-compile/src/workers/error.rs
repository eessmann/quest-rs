//! Typed failures shared across optional candidate generation and verification passes.
use crate::Error;

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
	#[error(transparent)]
	Generator(crate::GenerationError),
	#[error(transparent)]
	Circuit(#[from] Error),
	#[cfg(feature = "workers")]
	#[error(transparent)]
	Worker(#[from] quest_optimizer_client::Error),
	#[error(transparent)]
	Mathematics(#[from] quest_math::Error),
	#[error("worker transformation resource limit: {0}")]
	Budget(&'static str),
	#[error("certified worker output rejected after request: {0}")]
	RejectedOutput(&'static str),
	#[error("explicit ordering constraints are not supported by this worker transformation")]
	Ordering,
}
impl From<crate::GenerationError> for WorkerError {
	fn from(error: crate::GenerationError) -> Self {
		match error {
			// Process backends share the existing worker scheduling contract:
			// a decline permits another generator, timeout stops bounded search,
			// and invalid envelopes/certificates remain hard typed failures.
			#[cfg(feature = "workers")]
			crate::GenerationError::Process(error) => Self::Worker(error),
			error => Self::Generator(error),
		}
	}
}

impl From<quest_language::angle::Error> for WorkerError {
	fn from(error: quest_language::angle::Error) -> Self {
		Self::Circuit(error.into())
	}
}
