//! QSVT preparation, envelope and stage execution error types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
	InputProjection,
	Main,
	BridgeProjection,
	Continuation,
	OutputProjection,
	Readout,
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
	#[error(transparent)]
	Runtime(#[from] crate::Error),
	#[error(transparent)]
	Model(#[from] quest_qsvt::Error),
	/// The stage that failed and the number of preceding stages that completed.
	/// The input projection includes the initial norm. A count never grants
	/// access to the state of a failed run.
	#[error("QSVT {stage:?} failed after {completed_stages} completed stages: {source}")]
	Execution {
		stage: Stage,
		completed_stages: usize,
		#[source]
		source: crate::Error,
	},
	#[error("conditioning requires strictly positive finite retained mass")]
	ZeroSuccess,
	/// One component of an apply's execution envelope is above the owner's ceiling.
	#[error("execution envelope: {component} {required} exceeds the ceiling {ceiling}")]
	Ceiling {
		component: &'static str,
		required: usize,
		ceiling: usize,
	},
}
/// A collective step's rejection arrives through the runtime error it belongs to.
impl From<crate::collective::Rejection> for Error {
	fn from(rejection: crate::collective::Rejection) -> Self {
		Self::Runtime(rejection.into())
	}
}
