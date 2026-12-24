//! The case catalogue: every named physical problem, admitted once and then assembled.
//!
//! ```
//! use quest_cfd::cases::{CaseId, CaseObservables, CaseRequest};
//!
//! let admitted = CaseRequest::new(CaseId::Burgers).admit()?;
//! let case = admitted.assemble()?;
//! let reference = case.reference(admitted.reference_defaults())?;
//! assert_eq!(reference.independent_dimension, 8);
//! assert!(matches!(
//!     reference.observables,
//!     CaseObservables::Burgers(burgers) if burgers.cole_hopf_l2_error < 1e-3
//! ));
//! # Ok::<(), quest_cfd::CfdError>(())
//! ```

mod admission;
mod box_case;
pub mod burgers;
mod catalogue;
mod contract;
pub mod kdv;
pub mod physical_model;
mod reference;
pub(crate) mod reference_rk4;

pub use admission::{AdmittedCase, CaseDimensions, CaseRequest, HistoryDefaults};
pub use box_case::{BoxObservables, BoxPressure, VelocityProbe};
pub use catalogue::{Case, CaseDiagnostics, CaseId};
pub use contract::BenchmarkContract;
pub use reference::{
	BurgersObservables, CaseObservables, ClassicalReference, KdvObservables, ReferenceRequest,
	SmokeObservables,
};
