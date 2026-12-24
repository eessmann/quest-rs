//! A case's classical reference: the drift integrated by RK4, with that case's observables.
use super::{BoxObservables, CaseId};
use crate::{
	cases::kdv::KdvMode, geometry::bdm::PressureRecovery, geometry::cylinder::CylinderSnapshot,
};

/// How long to integrate, and at most how much work to spend on it.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct ReferenceRequest {
	/// Step size in physical time.
	pub dt: f64,
	/// Number of RK4 steps.
	pub steps: u32,
	/// Greatest admitted modeled work, `steps * work_per_step`.
	pub max_work: usize,
}

impl ReferenceRequest {
	/// The work limit of a request that does not state one.
	pub const DEFAULT_MAX_WORK: usize = 1_000_000_000;
}

/// An executed classical reference; never evidence of quantum execution.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ClassicalReference {
	/// The integrated case.
	pub case: CaseId,
	/// What was integrated, and how.
	pub method: String,
	/// Physical polynomial order.
	pub physical_order: usize,
	/// Final physical time.
	pub time: f64,
	/// Step size.
	pub dt: f64,
	/// Accepted RK4 steps.
	pub steps: u32,
	/// Complete independent coordinate count.
	pub independent_dimension: usize,
	/// Modeled work of the complete trajectory; assembly is separate.
	pub integration_modeled_work: usize,
	/// The work limit it was admitted under.
	pub integration_work_limit: usize,
	/// Every final independent coordinate.
	pub final_state: Vec<f64>,
	/// What the case observes at the final time.
	#[serde(flatten)]
	pub observables: CaseObservables,
}

/// Observables of each kind of case.
#[allow(
	clippy::large_enum_variant,
	reason = "one value per executed reference, matched by its caller"
)]
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CaseObservables {
	/// The five-coordinate periodic flow.
	Smoke(SmokeObservables),
	/// Viscous Burgers against its Cole–Hopf solution.
	Burgers(BurgersObservables),
	/// `KdV`, or its linear Airy validation problem.
	Kdv(KdvObservables),
	/// A Taylor–Green or cavity box.
	Box(BoxObservables),
	/// Flow around the DFG cylinder.
	Cylinder(CylinderSnapshot),
}

/// What the smoke case observes.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SmokeObservables {
	/// Final kinetic energy.
	pub energy: f64,
	/// Pressure and constraint multipliers with their residuals.
	pub pressure: PressureRecovery,
}

/// What the Burgers case observes.
#[derive(Clone, Debug, serde::Serialize)]
pub struct BurgersObservables {
	/// Physical DG cells.
	pub cells: u32,
	/// Kinematic viscosity.
	pub viscosity: f64,
	/// Initial quadrature energy.
	pub initial_energy: f64,
	/// Final quadrature energy.
	pub final_energy: f64,
	/// Independently integrated velocity error against the Cole–Hopf solution.
	pub cole_hopf_l2_error: f64,
}

/// What the `KdV` and Airy cases observe.
#[derive(Clone, Debug, serde::Serialize)]
pub struct KdvObservables {
	/// Physical DG cells.
	pub cells: u32,
	/// The integrated equation.
	pub mode: KdvMode,
	/// Initial combined squared L2 norm.
	pub initial_energy: f64,
	/// Final combined squared L2 norm; RK4 does not conserve this exactly.
	pub final_energy: f64,
	/// Initial physical and auxiliary integrals.
	pub initial_masses: [f64; 2],
	/// Final physical and auxiliary integrals.
	pub final_masses: [f64; 2],
	/// Auxiliary field norm, which is never silently set to zero.
	pub auxiliary_l2_norm: f64,
	/// Analytic Airy error, absent for nonlinear `KdV`.
	pub airy_l2_error: Option<f64>,
}
