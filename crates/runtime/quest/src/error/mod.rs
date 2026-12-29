//! Runtime error taxonomy, structured interpreter errors and diagnostic reports.
mod report;
mod structured;

pub use structured::StructuredExecutionError;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
	#[error("invalid qubit count {0}")]
	QubitCount(usize),
	#[error("index {index} is outside 0..{bound}")]
	Index { index: usize, bound: usize },
	#[error("dimension or allocation size overflow")]
	Overflow,
	#[error("memory budget exceeded: requested {requested} bytes, available {available}")]
	Budget { requested: usize, available: usize },
	#[error("could not reserve host memory")]
	Allocation,
	#[error("invalid value: {0}")]
	Value(&'static str),
	#[error("unsupported capability: {0}")]
	Unsupported(&'static str),
	#[error("native configuration changed since preparation")]
	ConfigurationChanged,
	#[error("register shape or kind does not match the executable")]
	RegisterMismatch,
	/// A failed run left the state unspecified.
	#[error(
		"register state is indeterminate after a failed run. Reinitialize it or call accept_indeterminate_state() for debugging"
	)]
	IndeterminateRegister,
	#[error("register or environment deployment does not match the target publication: {reason}")]
	DeploymentMismatch { reason: &'static str },
	/// A finite region failed at the given instruction. Counts include only
	/// successful measurements and resets, once per qubit.
	#[error(
		"execution failed at instruction {instruction} after {completed_measurements} measurement{} and {completed_resets} reset{}: {source}",
		if *.completed_measurements == 1 { "" } else { "s" },
		if *.completed_resets == 1 { "" } else { "s" }
	)]
	Execution {
		instruction: usize,
		completed_measurements: usize,
		completed_resets: usize,
		#[source]
		source: Box<Self>,
	},
	#[error("QuEST failed while {operation}: {source}")]
	Backend {
		operation: &'static str,
		#[source]
		source: quest_sys::QuestError,
	},
	#[error(transparent)]
	Circuit(#[from] quest_compile::Error),
	#[error(transparent)]
	Language(Box<quest_compile::LanguageError>),
	#[error(transparent)]
	StructuredExecution(Box<StructuredExecutionError>),
	/// A report on the group root failed. Its destination may contain partial output.
	#[error("root report failed: {0}")]
	RootIo(#[source] std::io::Error),
	/// A collective step was rejected by another rank, or its common inputs differed.
	#[error(transparent)]
	Rejected(#[from] crate::collective::Rejection),
}
impl From<quest_compile::LanguageError> for Error {
	fn from(error: quest_compile::LanguageError) -> Self {
		Self::Language(Box::new(error))
	}
}

pub trait BackendResult<T> {
	fn context(self, operation: &'static str) -> Result<T>;
}
impl<T> BackendResult<T> for quest_sys::QuestResult<T> {
	fn context(self, operation: &'static str) -> Result<T> {
		self.map_err(|source| Error::Backend { operation, source })
	}
}

impl From<quest_compile::language::angle::Error> for Error {
	fn from(value: quest_compile::language::angle::Error) -> Self {
		Self::Circuit(value.into())
	}
}

impl From<quest_compile::language::matrix::Error> for Error {
	fn from(value: quest_compile::language::matrix::Error) -> Self {
		Self::Circuit(value.into())
	}
}
