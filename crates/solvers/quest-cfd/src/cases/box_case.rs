//! Taylor–Green and cavity boxes at either physical order, over one internal flow seam.
use super::{BenchmarkContract, CaseId};
use crate::{
	CfdError,
	cases::physical_model::PhysicalModel,
	geometry::bdm::AssemblyDiagnostics,
	geometry::box_geometry::BoxGeometry,
	geometry::simplex::{SimplexBdm, SimplexPressureRecovery},
	physical_space::{PhysicalPressureRecovery, PhysicalSpace},
	readout::cavity_observations::{Cavity3dObservations, cavity_3d_probes},
};

type Point = [f64; 3];

/// Everything a box case observes, over whichever assembly its order selects.
///
/// `BDM1` boxes run on the simplex assembly and `BDM2` boxes on the physical space, so the two
/// box assemblies stay an independent pair (ADR-0002).
trait BoxFlow: PhysicalModel + std::fmt::Debug {
	fn diagnostics(&self) -> &AssemblyDiagnostics;
	fn project(&self, field: fn(Point) -> Point) -> Result<Vec<f64>, CfdError>;
	fn enstrophy(&self, state: &[f64]) -> Result<f64, CfdError>;
	fn gradient_dissipation(&self, state: &[f64]) -> Result<f64, CfdError>;
	/// Velocities by the first-containing-cell trace convention.
	fn velocities(&self, state: &[f64], points: &[Point]) -> Result<Vec<Point>, CfdError>;
	fn pressure(&self, state: &[f64]) -> Result<BoxPressure, CfdError>;
	fn velocity_error(
		&self,
		state: &[f64],
		exact: &dyn Fn(Point) -> Point,
	) -> Result<f64, CfdError>;
	/// The error of the pressure that `state` recovers.
	fn pressure_error(&self, state: &[f64], exact: &dyn Fn(Point) -> f64) -> Result<f64, CfdError>;
}

impl BoxFlow for SimplexBdm {
	fn diagnostics(&self) -> &AssemblyDiagnostics {
		self.diagnostics()
	}
	fn project(&self, field: fn(Point) -> Point) -> Result<Vec<f64>, CfdError> {
		self.project_velocity(field)
	}
	fn enstrophy(&self, state: &[f64]) -> Result<f64, CfdError> {
		self.enstrophy(state)
	}
	fn gradient_dissipation(&self, state: &[f64]) -> Result<f64, CfdError> {
		self.gradient_dissipation(state)
	}
	fn velocities(&self, state: &[f64], points: &[Point]) -> Result<Vec<Point>, CfdError> {
		self.sample_velocities(state, points)
	}
	fn pressure(&self, state: &[f64]) -> Result<BoxPressure, CfdError> {
		Ok(BoxPressure::Bdm1(self.reconstruct_pressure(state)?))
	}
	fn velocity_error(
		&self,
		state: &[f64],
		exact: &dyn Fn(Point) -> Point,
	) -> Result<f64, CfdError> {
		self.velocity_error_l2(state, exact)
	}
	fn pressure_error(&self, state: &[f64], exact: &dyn Fn(Point) -> f64) -> Result<f64, CfdError> {
		self.pressure_error_l2(&self.reconstruct_pressure(state)?.cell_pressure, exact)
	}
}

impl BoxFlow for PhysicalSpace {
	fn diagnostics(&self) -> &AssemblyDiagnostics {
		self.diagnostics()
	}
	fn project(&self, field: fn(Point) -> Point) -> Result<Vec<f64>, CfdError> {
		self.project_velocity(field)
	}
	fn enstrophy(&self, state: &[f64]) -> Result<f64, CfdError> {
		self.enstrophy(state)
	}
	fn gradient_dissipation(&self, state: &[f64]) -> Result<f64, CfdError> {
		self.gradient_dissipation(state)
	}
	fn velocities(&self, state: &[f64], points: &[Point]) -> Result<Vec<Point>, CfdError> {
		points
			.iter()
			.map(|&point| self.sample_velocity(state, point))
			.collect()
	}
	fn pressure(&self, state: &[f64]) -> Result<BoxPressure, CfdError> {
		Ok(BoxPressure::Bdm2(self.reconstruct_pressure(state)?))
	}
	fn velocity_error(
		&self,
		state: &[f64],
		exact: &dyn Fn(Point) -> Point,
	) -> Result<f64, CfdError> {
		self.velocity_error_l2(state, exact)
	}
	fn pressure_error(&self, state: &[f64], exact: &dyn Fn(Point) -> f64) -> Result<f64, CfdError> {
		self.pressure_error_l2(state, exact)
	}
}

/// A benchmark box: its contract, its admitted geometry, and one assembled flow.
#[derive(Debug)]
pub(super) struct BoxCase {
	id: CaseId,
	reynolds: u32,
	viscosity: f64,
	geometry: BoxGeometry,
	flow: Box<dyn BoxFlow>,
}

impl BoxCase {
	/// Assemble the flow and project the family's initial velocity.
	pub(super) fn assemble(
		contract: &BenchmarkContract,
		reynolds: u32,
		geometry: BoxGeometry,
		order: usize,
	) -> Result<(Self, Vec<f64>), CfdError> {
		let viscosity = contract.viscosity(reynolds)?;
		let flow: Box<dyn BoxFlow> = if order == 1 {
			Box::new(SimplexBdm::box_mesh(geometry, viscosity)?)
		} else {
			Box::new(PhysicalSpace::box_mesh(geometry, viscosity, order)?)
		};
		let initial = match contract.id {
			CaseId::Tgv2d => flow.project(taylor_green_2d)?,
			CaseId::Tgv3d => flow.project(taylor_green_3d)?,
			_ => vec![0.; flow.dimension()],
		};
		Ok((
			Self {
				id: contract.id,
				reynolds,
				viscosity,
				geometry,
				flow,
			},
			initial,
		))
	}

	pub(super) fn model(&self) -> &dyn PhysicalModel {
		self.flow.as_ref()
	}

	pub(super) fn diagnostics(&self) -> &AssemblyDiagnostics {
		self.flow.diagnostics()
	}

	#[allow(
		clippy::arithmetic_side_effects,
		reason = "finite physical scales of an admitted box; the model checks the state"
	)]
	pub(super) fn observe(&self, state: &[f64], time: f64) -> Result<BoxObservables, CfdError> {
		let flow = self.flow.as_ref();
		let extent = self.geometry.extent();
		let spatial = self.geometry.dimension() == 3;
		let volume = if spatial {
			extent * extent * extent
		} else {
			extent * extent
		};
		let half = extent * 0.5;
		let center = [half, half, if spatial { half } else { 0. }];
		let center_velocity = flow
			.velocities(state, &[center])?
			.first()
			.copied()
			.ok_or(CfdError::Assembly("missing center velocity"))?;
		let (analytic_velocity_error_l2, analytic_pressure_error_l2) = if self.id == CaseId::Tgv2d {
			let decay = (-2. * self.viscosity * time).exp();
			let velocity = |point| taylor_green_2d(point).map(|v| v * decay);
			let pressure =
				|[x, y, _]: Point| 0.25 * ((2. * x).cos() + (2. * y).cos()) * decay * decay;
			(
				Some(flow.velocity_error(state, &velocity)?),
				Some(flow.pressure_error(state, &pressure)?),
			)
		} else {
			(None, None)
		};
		let sample = |points: &[Point]| flow.velocities(state, points);
		let (centerline_profiles, midplane_samples, primary_vortex_candidate) =
			if matches!(self.id, CaseId::Cavity2d | CaseId::Cavity3d) {
				cavity_probes(spatial, sample)?
			} else {
				(Vec::new(), Vec::new(), None)
			};
		let cavity_3d = if self.id == CaseId::Cavity3d {
			Some(cavity_3d_probes(sample)?)
		} else {
			None
		};
		Ok(BoxObservables {
			reynolds: self.reynolds,
			mean_kinetic_energy: flow.energy(state)? / volume,
			mean_enstrophy: flow.enstrophy(state)? / volume,
			mean_gradient_dissipation: flow.gradient_dissipation(state)? / volume,
			drift_l2: flow
				.drift(state)?
				.iter()
				.fold(0_f64, |norm, v| norm.hypot(*v)),
			pressure: flow.pressure(state)?,
			center_velocity,
			analytic_velocity_error_l2,
			analytic_pressure_error_l2,
			centerline_profiles,
			midplane_samples,
			primary_vortex_candidate,
			cavity_3d,
		})
	}
}

#[allow(clippy::arithmetic_side_effects)]
fn taylor_green_2d([x, y, _]: Point) -> Point {
	[x.sin() * y.cos(), -x.cos() * y.sin(), 0.]
}
#[allow(clippy::arithmetic_side_effects)]
fn taylor_green_3d([x, y, z]: Point) -> Point {
	[
		x.sin() * y.cos() * z.cos(),
		-x.cos() * y.sin() * z.cos(),
		0.,
	]
}

/// What a Taylor–Green or cavity reference observes at its final time.
#[derive(Clone, Debug, serde::Serialize)]
pub struct BoxObservables {
	/// Selected Reynolds number.
	pub reynolds: u32,
	/// Kinetic energy averaged over physical volume.
	pub mean_kinetic_energy: f64,
	/// Enstrophy averaged over physical volume.
	pub mean_enstrophy: f64,
	/// Physical elementwise gradient dissipation divided by domain volume.
	pub mean_gradient_dissipation: f64,
	/// Norm of the complete mass-coordinate drift; a steady-state diagnostic, not certification.
	pub drift_l2: f64,
	/// Full momentum, continuity and mean-zero pressure recovery evidence.
	pub pressure: BoxPressure,
	/// Velocity at the geometric center, using the first-cell DG trace convention.
	pub center_velocity: [f64; 3],
	/// Analytic velocity error for 2D Taylor-Green only; absent for other cases.
	pub analytic_velocity_error_l2: Option<f64>,
	/// Analytic mean-zero pressure error, available only for 2D Taylor-Green.
	pub analytic_pressure_error_l2: Option<f64>,
	/// Centerline x/y velocity profiles for cavity families.
	pub centerline_profiles: Vec<VelocityProbe>,
	/// Sampled cavity midplane velocity field (z=0 in 2D and z=L/2 in 3D).
	pub midplane_samples: Vec<VelocityProbe>,
	/// 2D cavity candidate from the largest absolute sampled streamfunction; coarse, not certified.
	pub primary_vortex_candidate: Option<[f64; 3]>,
	/// Fixed transverse-plane samples and spanwise reflection diagnostics for the 3D cavity.
	pub cavity_3d: Option<Cavity3dObservations>,
}

/// Pressure recovered with its residuals, in the modes its velocity order carries.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
pub enum BoxPressure {
	/// One mean per cell.
	Bdm1(SimplexPressureRecovery),
	/// Every local linear mode.
	Bdm2(PhysicalPressureRecovery),
}

/// A physical velocity probe with an explicit DG trace convention.
#[derive(Clone, Debug, serde::Serialize)]
pub struct VelocityProbe {
	/// Physical coordinate.
	pub point: [f64; 3],
	/// First-containing-cell velocity trace.
	pub velocity: [f64; 3],
}

type CavityProbes = (Vec<VelocityProbe>, Vec<VelocityProbe>, Option<Point>);

#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
fn cavity_probes(
	spatial: bool,
	sample: impl Fn(&[Point]) -> Result<Vec<Point>, CfdError>,
) -> Result<CavityProbes, CfdError> {
	let z = if spatial { 0.5 } else { 0. };
	let mut lines = Vec::new();
	for i in 0..=10 {
		let t = f64::from(i) / 10.;
		lines.extend([[0.5, t, z], [t, 0.5, z]]);
	}
	let line_values = sample(&lines)?;
	let profiles = lines
		.iter()
		.copied()
		.zip(line_values)
		.map(|(point, velocity)| VelocityProbe { point, velocity })
		.collect();
	let mut plane = Vec::new();
	for i in 0..=10 {
		for j in 0..=10 {
			plane.push([f64::from(i) / 10., f64::from(j) / 10., z]);
		}
	}
	let plane_values = sample(&plane)?;
	let mut candidate = None;
	let mut largest = 1e-14_f64;
	if !spatial {
		for i in 1..10 {
			let mut psi = 0.;
			for j in 1..10 {
				psi = 0.05_f64.mul_add(
					plane_values[i * 11 + j - 1][0] + plane_values[i * 11 + j][0],
					psi,
				);
				if psi.abs() > largest {
					largest = psi.abs();
					candidate = Some(plane[i * 11 + j]);
				}
			}
		}
	}
	let samples = plane
		.into_iter()
		.zip(plane_values)
		.map(|(point, velocity)| VelocityProbe { point, velocity })
		.collect();
	Ok((profiles, samples, candidate))
}
