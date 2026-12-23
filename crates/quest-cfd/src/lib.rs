//! Full constrained BDM1 incompressible DG foundation.

/// The unit tests share the integration tests' support module, which names this crate.
#[cfg(all(test, feature = "distributed"))]
extern crate self as quest_cfd;

mod bdm;
mod storage;
pub use bdm::{AssemblyDiagnostics, PeriodicBdm1, PressureRecovery};
pub mod configuration;
pub mod configuration_diagnostics;
pub mod configuration_flux;
pub mod configuration_weak;
pub mod history;
pub mod history_spectrum;
pub mod solve;
pub mod temporal_layout;

use std::borrow::Cow;

/// Invalid data or a failed numerical certificate.
#[derive(Debug, thiserror::Error)]
pub enum CfdError {
	#[error(transparent)]
	Algebra(#[from] mathcore::arithmetic::ArithmeticError),
	#[error(transparent)]
	Arithmetic(#[from] quest_numerics::arithmetic::ArithmeticError),
	#[error(transparent)]
	Qsvt(#[from] quest_qsvt::Error),
	#[error(transparent)]
	Numerical(#[from] quest_numerics::Error),
	#[error("invalid CFD input: {0}")]
	InvalidInput(&'static str),
	#[error("assembly certificate failed: {0}")]
	Assembly(&'static str),
	#[error("case execution is unsupported: {0}")]
	Unsupported(String),
	/// A request gives a parameter a value that it cannot have.
	#[error("{parameter} {requirement}")]
	InvalidParameter {
		/// The request's own name of it.
		parameter: &'static str,
		/// What the value has to be, as the rest of a sentence about the parameter.
		requirement: Cow<'static, str>,
	},
	/// A case request sets a parameter that its case does not take.
	#[error("case {case} takes no {parameter}")]
	InapplicableParameter {
		case: cases::CaseId,
		parameter: &'static str,
	},
	/// A lift request sets a field that its lift, over its initial ensemble, does not take.
	#[error("the {lift} lift of a {ensemble} ensemble takes no {parameter}")]
	InapplicableLiftParameter {
		lift: lift::LiftKind,
		ensemble: lift::EnsembleKind,
		parameter: &'static str,
	},
	/// A classical integration stopped before its last step.
	#[error(transparent)]
	Integration(Box<physical_model::IntegrationFailure>),
	/// A collective step was rejected by another rank, or its common inputs differed.
	#[cfg(feature = "quantum")]
	#[error(transparent)]
	Rejected(#[from] quest::collective::Rejection),
}

/// Reject a request's parameter, saying what its value has to be.
pub(crate) fn invalid_parameter(
	parameter: &'static str,
	requirement: impl Into<Cow<'static, str>>,
) -> CfdError {
	CfdError::InvalidParameter {
		parameter,
		requirement: requirement.into(),
	}
}

/// One collective step of admission only: every rank's local `Result` is its vote,
/// and the value is published at the commit point.
#[cfg(feature = "distributed")]
pub(crate) fn stage<T>(
	env: &quest::collective::CollectiveEnvironment<'_, '_>,
	operation: quest::collective::Operation,
	admission: impl FnOnce(
		&mut quest::collective::Step<'_, quest::collective::CollectiveEnvironment<'_, '_>>,
	) -> Result<T, CfdError>,
) -> Result<T, CfdError> {
	use quest::collective::ExecutionContext as _;
	env.step(operation, &[], |step| {
		let value = admission(step)?;
		step.commit(value, |value, _| Ok(value))
	})
}

/// The environment's node placement for `ranks` ranks: how many share one node,
/// capped at the communicator size, and the bytes that node may hold.
#[cfg(feature = "distributed")]
pub(crate) const fn node_limits(
	env: &quest::collective::CollectiveEnvironment<'_, '_>,
	ranks: usize,
) -> (usize, usize) {
	let placement = env.node_placement();
	(
		placement.ranks_per_node(ranks),
		placement.node_budget.bytes(),
	)
}

/// A `quest` error, keeping a collective rejection as this crate's own.
#[cfg(feature = "distributed")]
#[allow(
	clippy::needless_pass_by_value,
	reason = "map_err consumes backend errors"
)]
pub(crate) fn from_quest(error: quest::Error) -> CfdError {
	match error {
		quest::Error::Rejected(rejection) => CfdError::Rejected(rejection),
		other => CfdError::Unsupported(other.to_string()),
	}
}
pub mod cases;
pub mod cavity_observations;
pub mod constructed_resources;
pub mod cylinder;
pub mod cylinder_high_order;
pub mod observations;
pub mod resources;
pub mod simplex;

pub mod box_geometry;
pub mod burgers;
pub mod carleman;
pub mod classical_history;
pub mod polynomial;

pub mod kdv;

pub mod lift;

pub mod physical_model;
pub mod physical_space;

pub mod stream_history;

#[cfg(feature = "distributed")]
pub mod distributed_history;

pub mod carleman_certificate;

pub mod carleman_recipe;

pub mod coordinate_values;
pub mod kvn_recipe;

pub mod probability_observation;

#[cfg(feature = "distributed")]
pub mod box_kvn_history;

pub mod temporal_encoding;
pub mod temporal_observation;

pub mod physical_observation;

/// Bounded common-ensemble classical history validation.
pub mod paired_history;

mod reference_rk4;
