//! The two lifts behind one value: admit one flat request, and lift a case onto a temporal grid.
//!
//! A lift carries a case's nonlinear ODE as a linear system over more coordinates. Its stored and
//! streamed histories are built independently of each other from one request. What it reads out
//! stays one of two variants, because the two lifts read out different things (ADR-0013).
//!
//! ```
//! use quest_cfd::{
//!     cases::{CaseId, CaseRequest, ReferenceRequest},
//!     lift::{LiftKind, LiftLimits, LiftOutcome, LiftReadout, LiftRequest, LiftedError},
//!     histories::temporal_layout::{TemporalGrid, TemporalOrder},
//! };
//!
//! let case = CaseRequest::new(CaseId::Burgers).admit()?.assemble()?;
//! let request = LiftRequest {
//!     carleman_order: Some(2),
//!     ..LiftRequest::new(LiftKind::Carleman)
//! };
//! let grid = TemporalGrid::new(0.01, 1, TemporalOrder::Dg1)?;
//! let LiftOutcome::Lifted(lift) = request.admit()?.lift(&case, &grid, LiftLimits::default())?
//! else {
//!     panic!("Burgers starts in motion");
//! };
//! assert_eq!(lift.dimension(), 44);
//! let reference = lift.lifted_reference(ReferenceRequest {
//!     dt: 0.001,
//!     steps: 10,
//!     max_work: ReferenceRequest::DEFAULT_MAX_WORK,
//! })?;
//! assert!(matches!(
//!     reference.error,
//!     LiftedError::Moments(error) if error.coordinates < 1e-7
//! ));
//! assert!(matches!(
//!     reference.lifted,
//!     LiftReadout::Moments(moments) if !moments.truncation.accuracy_established()
//! ));
//! # Ok::<(), quest_cfd::CfdError>(())
//! ```
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Admitted layouts bound every sum of node blocks; readouts reject nonfinite results"
)]

pub mod carleman;
pub mod ensemble;
pub mod kvn;
mod request;
mod value;

pub use carleman::{CarlemanDegreeOne, CarlemanLift, MomentReadout, TruncationStatus};
pub use ensemble::{EnsembleReference, InitialEnsemble, SampledEnsemble};
pub use kvn::{EnsembleReadout, KvnLift};
pub use request::{
	AdmittedLift, EnsembleKind, EstimateAllowances, LiftEstimate, LiftKind, LiftLimits,
	LiftRequest, MAX_CARLEMAN_ORDER, MAX_CONFIGURATION_ORDER,
};
pub use value::{
	AdapterEvidence, EnsembleError, Lift, LiftAdapter, LiftEvidence, LiftOutcome, LiftReadout,
	LiftedError, LiftedReference, MomentError, ReadoutTime, ZeroEvidence, ZeroTrajectory,
};
