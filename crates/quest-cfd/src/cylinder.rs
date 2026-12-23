//! Explicit polygonal cylinder geometry, stationary boundary liftings and full DG references.
//!
//! Straight BDM1 facets approximate the circular boundary. Reports preserve the
//! geometric deviation; these tiny meshes are not benchmark-convergence evidence.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::manual_midpoint
)]
use crate::{
	CfdError,
	cases::{BenchmarkContract, CaseId},
	invalid_parameter,
	physical_model::PhysicalModel,
	simplex::{BoundaryFacet, SimplexBdm, SimplexPressureRecovery},
};

/// Center, radius and channel walls of the DFG geometry.
const CENTER: [f64; 2] = [0.2, 0.2];
const RADIUS: f64 = 0.05;
const CHANNEL: [f64; 4] = [0., 2.2, 0., 0.41];

/// The mesh around the cylinder: rays from its center and layers out to the channel walls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CylinderMesh {
	/// Equal angular sectors, 4 to 64; rays through the channel's corners are added to them.
	pub sectors: u32,
	/// Radial layers, 1 to 8.
	pub layers: u32,
}

impl Default for CylinderMesh {
	fn default() -> Self {
		Self {
			sectors: 4,
			layers: 1,
		}
	}
}

/// The DFG 2D-2 flow around a polygonal cylinder, with its geometry approximation explicit.
#[derive(Clone, Debug)]
pub struct CylinderFlow {
	/// Frozen physical geometry, boundary and Reynolds numbers.
	pub contract: BenchmarkContract,
	/// Reynolds number admitted by that contract.
	pub reynolds: u32,
	/// Complete BDM1/P0 DG ODE on the declared polygonal mesh.
	pub model: SimplexBdm,
	/// Full projected initial velocity with stationary normal lifting included.
	pub initial_state: Vec<f64>,
	/// Maximum inward radial deviation of a polygonal cylinder facet from the circle.
	pub maximum_geometry_deviation: f64,
	/// Number of circular boundary segments in each cross section.
	pub cylinder_segments: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct PlanarMesh {
	pub(crate) vertices: Vec<[f64; 3]>,
	pub(crate) cells: Vec<Vec<usize>>,
	pub(crate) boundaries: Vec<BoundaryFacet>,
	pub(crate) deviation: f64,
	pub(crate) segments: usize,
}

impl CylinderMesh {
	/// Triangulate the channel; the outlet alone keeps a natural boundary.
	pub(crate) fn planar(self) -> Result<PlanarMesh, CfdError> {
		let Self { sectors, layers } = self;
		if !(4..=64).contains(&sectors) {
			return Err(invalid_parameter(
				"cylinder_sectors",
				"must be from 4 to 64",
			));
		}
		if !(1..=8).contains(&layers) {
			return Err(invalid_parameter("cylinder_layers", "must be from 1 to 8"));
		}
		let angles = ray_angles(sectors);
		let count = angles.len();
		let vertices = ray_vertices(&angles, layers);
		let layers =
			usize::try_from(layers).map_err(|_| CfdError::InvalidInput("layer count overflow"))?;
		let (boundaries, deviation) = planar_boundaries(&vertices, &angles, layers);
		Ok(PlanarMesh {
			vertices,
			cells: ring_cells(count, layers),
			boundaries,
			deviation,
			segments: count,
		})
	}

	/// Local velocity coefficients and constraint rank, without assembling the flow.
	///
	/// Each triangle has six coefficients and one divergence row; each edge but the outlet's has
	/// two normal rows. The natural outlet fixes the pressure level, so every row is independent.
	/// # Errors
	/// Rejects sector and layer counts outside the admitted mesh.
	pub(crate) fn chart_dimensions(self) -> Result<(usize, usize), CfdError> {
		let mesh = self.planar()?;
		let cells = mesh.cells.len();
		// Every edge but those on the boundary belongs to two triangles.
		let interior = (3 * cells - mesh.boundaries.len()) / 2;
		let prescribed = mesh
			.boundaries
			.iter()
			.filter(|facet| facet.velocity.is_some())
			.count();
		Ok((6 * cells, 2 * (interior + prescribed) + cells))
	}
}

/// Equal sectors plus a ray through each channel corner, coincident rays merged.
fn ray_angles(sectors: u32) -> Vec<f64> {
	let mut angles: Vec<_> = (0..sectors)
		.map(|i| std::f64::consts::TAU * f64::from(i) / f64::from(sectors))
		.collect();
	for x in [CHANNEL[0], CHANNEL[1]] {
		for y in [CHANNEL[2], CHANNEL[3]] {
			angles.push(f64::atan2(y - CENTER[1], x - CENTER[0]).rem_euclid(std::f64::consts::TAU));
		}
	}
	angles.sort_by(f64::total_cmp);
	angles.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
	angles
}

/// Rings of vertices interpolated between the cylinder and the channel walls along each ray.
fn ray_vertices(angles: &[f64], layers: u32) -> Vec<[f64; 3]> {
	let mut vertices = Vec::new();
	for layer in 0..=layers {
		let t = f64::from(layer) / f64::from(layers);
		for &angle in angles {
			let direction = [angle.cos(), angle.sin()];
			let rx = if direction[0] > 1e-14 {
				(CHANNEL[1] - CENTER[0]) / direction[0]
			} else if direction[0] < -1e-14 {
				(CHANNEL[0] - CENTER[0]) / direction[0]
			} else {
				f64::INFINITY
			};
			let ry = if direction[1] > 1e-14 {
				(CHANNEL[3] - CENTER[1]) / direction[1]
			} else if direction[1] < -1e-14 {
				(CHANNEL[2] - CENTER[1]) / direction[1]
			} else {
				f64::INFINITY
			};
			let radial = RADIUS * (1. - t) + rx.min(ry) * t;
			vertices.push([
				CENTER[0] + radial * direction[0],
				CENTER[1] + radial * direction[1],
				0.,
			]);
		}
	}
	vertices
}

fn ring_cells(count: usize, layers: usize) -> Vec<Vec<usize>> {
	let mut cells = Vec::new();
	for layer in 0..layers {
		for i in 0..count {
			let next = (i + 1) % count;
			let a = layer * count + i;
			let b = layer * count + next;
			let c = (layer + 1) * count + i;
			let d = (layer + 1) * count + next;
			cells.push(vec![a, c, d]);
			cells.push(vec![a, d, b]);
		}
	}
	cells
}

#[path = "cylinder_geometry.rs"]
mod explicit_rectangle;
pub(crate) use explicit_rectangle::{ExplicitGeometryEvidence, explicit_planar};

impl CylinderFlow {
	/// Assemble the DFG 2D-2 flow on an inscribed polygon with corner-aligned rays.
	/// # Errors
	/// Rejects Reynolds numbers outside the contract, invalid mesh controls, unbudgeted full
	/// dimensions and failed boundary or rank certificates. No physical modes are removed.
	pub fn new(reynolds: u32, mesh: CylinderMesh) -> Result<Self, CfdError> {
		let contract = BenchmarkContract::of(CaseId::Shedding2d)?;
		let viscosity = contract.viscosity(reynolds)?;
		let planar = mesh.planar()?;
		let model = SimplexBdm::from_mesh(
			2,
			&planar.vertices,
			&planar.cells,
			&planar.boundaries,
			&[],
			viscosity,
		)?;
		let initial_state = model.project_velocity(|_| [0.; 3])?;
		Ok(Self {
			contract,
			reynolds,
			model,
			initial_state,
			maximum_geometry_deviation: planar.deviation,
			cylinder_segments: planar.segments,
		})
	}

	fn observation_normalization(&self) -> Result<f64, CfdError> {
		self.contract.validate()?;
		self.contract.viscosity(self.reynolds)?;
		if self.contract.id != CaseId::Shedding2d || self.contract.dimension != 2 {
			return Err(CfdError::Unsupported(
				"pressure probe geometry is only implemented for DFG2D2".into(),
			));
		}
		let normalization =
			0.5 * self.contract.reference_velocity.powi(2) * self.contract.reference_length;
		if !normalization.is_finite()
			|| normalization <= 0.
			|| !self.maximum_geometry_deviation.is_finite()
			|| self.maximum_geometry_deviation < 0.
		{
			return Err(CfdError::InvalidInput(
				"invalid cylinder observation normalization or geometry",
			));
		}
		Ok(normalization)
	}

	/// Observe a caller-owned complete classical state at an admitted physical time.
	///
	/// Pressure probes use the frozen DFG front/back points and average incident
	/// fluid P0 traces. A single snapshot has no shedding-frequency information.
	/// # Errors
	/// Rejects malformed states, unknown probe geometry, times or physical recovery failures.
	pub fn snapshot_at(&self, state: &[f64], time: f64) -> Result<CylinderSnapshot, CfdError> {
		let normalization = self.observation_normalization()?;
		if !time.is_finite()
			|| time < self.contract.time_window[0]
			|| time > self.contract.time_window[1]
		{
			return Err(CfdError::InvalidInput(
				"cylinder snapshot outside frozen time window",
			));
		}
		let pressure = self.model.reconstruct_pressure(state)?;
		let pressure_probes = self
			.model
			.sample_pressures(&pressure.cell_pressure, &[[0.15, 0.2, 0.], [0.25, 0.2, 0.]])?;
		let pressure_difference = pressure_probes[0] - pressure_probes[1];
		if !pressure_difference.is_finite() {
			return Err(CfdError::InvalidInput("pressure difference overflow"));
		}
		let cylinder_force =
			self.model
				.boundary_force(state, &pressure.cell_pressure, "cylinder")?;
		let mean_kinetic_energy = self.model.energy(state)? / self.model.volume();
		let drag_coefficient = cylinder_force[0] / normalization;
		let lift_coefficient = cylinder_force[1] / normalization;
		let boundary_residual = self.model.boundary_residual(state)?;
		if [
			mean_kinetic_energy,
			drag_coefficient,
			lift_coefficient,
			boundary_residual,
		]
		.iter()
		.any(|v| !v.is_finite())
		{
			return Err(CfdError::InvalidInput("nonfinite cylinder observation"));
		}
		Ok(CylinderSnapshot {
			reynolds: self.reynolds,
			pressure,
			mean_kinetic_energy,
			cylinder_force,
			drag_coefficient,
			lift_coefficient,
			pressure_difference,
			maximum_geometry_deviation: self.maximum_geometry_deviation,
			boundary_residual,
		})
	}
}

/// What one complete state shows at a given time, with geometry and traction conventions explicit.
#[derive(Clone, Debug, serde::Serialize)]
pub struct CylinderSnapshot {
	/// Reynolds number of the observed flow.
	pub reynolds: u32,
	/// Full-rank pressure, momentum and continuity recovery.
	pub pressure: SimplexPressureRecovery,
	/// Mass-normalized kinetic energy over the actual polygonal domain.
	pub mean_kinetic_energy: f64,
	/// Full pressure plus viscous force on the polygonal cylinder.
	pub cylinder_force: [f64; 3],
	/// Drag coefficient using the contract's `U_ref`, diameter and span.
	pub drag_coefficient: f64,
	/// Lift coefficient using the same normalization.
	pub lift_coefficient: f64,
	/// Front-minus-back pressure, with incident-cell P0 trace averaging at each probe.
	pub pressure_difference: f64,
	/// Geometric error of the circle approximation.
	pub maximum_geometry_deviation: f64,
	/// Full prescribed normal and divergence residual.
	pub boundary_residual: f64,
}

/// Labelled cylinder and channel facets, and the polygon's largest deviation from the circle.
fn planar_boundaries(
	vertices: &[[f64; 3]],
	angles: &[f64],
	layers: usize,
) -> (Vec<BoundaryFacet>, f64) {
	let count = angles.len();
	let mut boundaries = Vec::new();
	let mut deviation = 0_f64;
	for i in 0..count {
		let next = (i + 1) % count;
		let delta = (angles[next] - angles[i]).rem_euclid(std::f64::consts::TAU);
		deviation = deviation.max(RADIUS * (1. - (0.5 * delta).cos()));
		boundaries.push(BoundaryFacet {
			vertices: vec![i, next],
			velocity: Some(vec![[0.; 3]; 2]),
			label: "cylinder".into(),
		});
		let edge = vec![layers * count + i, layers * count + next];
		let midpoint = [
			0.5 * (vertices[edge[0]][0] + vertices[edge[1]][0]),
			0.5 * (vertices[edge[0]][1] + vertices[edge[1]][1]),
		];
		let (label, velocity) = if (midpoint[0] - CHANNEL[1]).abs() < 1e-10 {
			("outlet", None)
		} else if (midpoint[0] - CHANNEL[0]).abs() < 1e-10 {
			let y0 = vertices[edge[0]][1];
			let y1 = vertices[edge[1]][1];
			let quadratic = -6. * (y1 - y0).powi(2) / 0.41_f64.powi(2);
			let values = [y0, y1]
				.map(|y| {
					[
						6. * y * (0.41 - y) / 0.41_f64.powi(2) - quadratic / 6.,
						0.,
						0.,
					]
				})
				.to_vec();
			("inlet", Some(values))
		} else {
			("far-wall", Some(vec![[0.; 3]; 2]))
		};
		boundaries.push(BoundaryFacet {
			vertices: edge,
			velocity,
			label: label.into(),
		});
	}
	(boundaries, deviation)
}
