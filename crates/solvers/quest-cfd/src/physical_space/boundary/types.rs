//! Public configuration, resource ledgers and handles for polynomial-time boundaries.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Admission bounds all complete physical arrays and finite quadrature arithmetic"
)]

use super::super::{PhysicalSpace, Point};
use crate::CfdError;

pub(super) const fn invalid() -> CfdError {
	CfdError::InvalidInput("polynomial physical boundary shape/constraint/resource failure")
}
pub(super) fn add(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_add(b).ok_or_else(invalid)
}
pub(super) fn mul(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_mul(b).ok_or_else(invalid)
}
pub(super) fn payload<T>(v: &Vec<T>) -> Result<usize, CfdError> {
	mul(v.capacity(), size_of::<T>())
}
pub(super) fn matrix(v: &Vec<Vec<f64>>) -> Result<usize, CfdError> {
	v.iter().try_fold(payload(v)?, |n, r| add(n, payload(r)?))
}
pub(super) fn finite(v: &[f64]) -> bool {
	v.iter().all(|x| x.is_finite())
}

/// Original exterior face index, outward normal and complete nodal trace ordering.
#[derive(Clone, Debug)]
pub struct BoundaryFacetLayout {
	pub face: usize,
	pub normal: Point,
	pub nodes: Vec<Point>,
}
/// One coefficient of t^k, with every broken velocity and full exterior trace mode.
///
/// Lifting/body force use cell, component, scalar-node order. Prescribed traces use
/// Dirichlet faces in `dirichlet_facets()` order, vertex nodes then edge midpoints.
/// Body force is physical acceleration, integrated against test functions with M.
#[derive(Clone, Debug)]
pub struct BoundaryTimeCoefficient {
	pub lifting: Vec<f64>,
	pub prescribed: Vec<Vec<Point>>,
	pub body_force: Vec<f64>,
}
impl BoundaryTimeCoefficient {
	/// Bounded reference helper; allocations are bounded by the admitted `PhysicalSpace`.
	/// # Errors
	/// Rejects failed allocation or invalid geometry.
	pub fn zero(space: &PhysicalSpace) -> Result<Self, CfdError> {
		let n = space.diagnostics.local_velocity_dimension;
		Ok(Self {
			lifting: vec![0.; n],
			body_force: vec![0.; n],
			prescribed: space
				.dirichlet_facets()?
				.iter()
				.map(|f| vec![[0.; 3]; f.nodes.len()])
				.collect(),
		})
	}
}
/// One time coefficient of prescribed `nu grad(u)n - p n` on every natural facet.
#[derive(Clone, Debug)]
pub struct NaturalTractionTimeCoefficient {
	pub values: Vec<Vec<Point>>,
}
impl NaturalTractionTimeCoefficient {
	/// Zero traction in the complete natural facet-node ordering.
	/// # Errors
	/// Rejects allocation or invalid geometry.
	pub fn zero(space: &PhysicalSpace) -> Result<Self, CfdError> {
		Ok(Self {
			values: space
				.natural_traction_facets()?
				.iter()
				.map(|f| vec![[0.; 3]; f.nodes.len()])
				.collect(),
		})
	}
}
/// Separate constructor, drift and pressure work ceilings; all are classical bounds.
#[derive(Clone, Copy, Debug)]
pub struct BoundaryLimits {
	pub max_time_degree: usize,
	pub max_bytes: usize,
	pub max_construction_work: usize,
	pub max_drift_work: usize,
	pub max_pressure_work: usize,
}
impl Default for BoundaryLimits {
	fn default() -> Self {
		Self {
			max_time_degree: 8,
			max_bytes: 256 * 1024 * 1024,
			max_construction_work: 1_000_000_000,
			max_drift_work: 1_000_000_000,
			max_pressure_work: usize::try_from(10_000_000_000_u64).unwrap_or(usize::MAX),
		}
	}
}
/// Managed source plus operation scratch; allocator/kernel metadata and RSS excluded.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct BoundaryResources {
	pub retained_bytes: usize,
	pub borrowed_space_bytes: usize,
	/// Mesh-declared other owners live during this source operation; absent when zero.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub external_retained_bytes: Option<usize>,
	pub peak_bytes: usize,
	pub construction_work: usize,
	pub drift_work: usize,
	pub pressure_work: usize,
}
/// Full joint extraction includes every direct physical residual query and exact
/// polynomial preparation. Output remains bounded numerical extraction evidence.
#[derive(Clone, Copy, Debug)]
pub struct BoundaryExtractionLimits {
	pub polynomial: quest_mathcore::multivariate::PolynomialLimits,
	pub max_drift_evaluations: usize,
	pub max_work: usize,
	/// Includes borrowed physical source, joint snapshot and transformed output.
	pub max_bytes: usize,
}
impl Default for BoundaryExtractionLimits {
	fn default() -> Self {
		Self {
			polynomial: quest_mathcore::multivariate::PolynomialLimits::default(),
			max_drift_evaluations: 10000,
			max_work: usize::try_from(10_000_000_000_u64).unwrap_or(usize::MAX),
			max_bytes: 512 * 1024 * 1024,
		}
	}
}
/// Conservative inviscid power and its independent central boundary expression.
#[derive(Clone, Copy, Debug)]
pub struct ConvectionPower {
	pub force_power: f64,
	pub boundary_power: f64,
}
/// Complete physical lifting u=Qa+ell(t), without projecting the supplied ell away.
///
/// Prescribed normal velocity is admitted only after coefficientwise full polynomial
/// continuity. Central boundary convection is polynomial and uses the full g; it
/// is neither an upwind inflow/outflow solver nor a claim of boundary stability.
/// Supports the original closed boxes and validated closed or mixed affine owners.
/// Mixed natural data are prescribed unsymmetrized viscous-pressure traction.
/// Distributed lifting uses a separate contract.
#[derive(Debug)]
pub struct PolynomialBoundary<'space> {
	pub(super) space: &'space PhysicalSpace,
	pub(super) coefficients: Vec<BoundaryTimeCoefficient>,
	pub(super) traction: Vec<NaturalTractionTimeCoefficient>,
	pub(super) trace_values: Vec<Vec<Vec<f64>>>,
	pub(super) lifting_projection: Vec<Vec<f64>>,
	pub(super) resources: BoundaryResources,
	pub(super) limits: BoundaryLimits,
}
