//! Exterior boundary facets, stationary lifting, boundary forces and velocity probes.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::manual_midpoint
)]

use super::{
	mesh::{BoxBoundary, Cell, Face, FacetIncidence, Point, dot, make_face, physical_cell, sub},
	operators::{SimplexBdm, constraints, mass_apply},
	pressure::projection_quadrature,
};
use crate::CfdError;
use std::collections::BTreeMap;

/// Exterior simplex facet with an explicit stationary velocity trace or natural outflow.
#[derive(Clone, Debug)]
pub struct BoundaryFacet {
	/// Global vertex identifiers in trace-value order.
	pub vertices: Vec<usize>,
	/// One velocity value per facet vertex; `None` is natural outflow.
	pub velocity: Option<Vec<[f64; 3]>>,
	/// Named boundary for traction/flux measurements.
	pub label: String,
}

/// Explicit correspondence of opposite periodic exterior facets.
#[derive(Clone, Debug)]
pub struct PeriodicFacets {
	/// Global vertex identifiers on one periodic side.
	pub left: Vec<usize>,
	/// Corresponding global vertex identifiers on the opposite side.
	pub right: Vec<usize>,
}

pub(super) fn boundary_values(cells: &[Cell], faces: &[Face], dimension: usize) -> Vec<f64> {
	let mut values = Vec::new();
	for face in faces {
		if !face.outflow {
			for node in 0..dimension {
				values.push(
					face.prescribed
						.as_ref()
						.map_or(0., |g| dot(&g[node], &face.normal)),
				);
			}
		}
	}
	values.resize(values.len() + cells.len(), 0.);
	values
}

pub(super) fn boundary_lifting(
	cells: &[Cell],
	faces: &[Face],
	dimension: usize,
	rows: &[Vec<f64>],
	chart: &[Vec<f64>],
) -> Result<Vec<f64>, CfdError> {
	let values = boundary_values(cells, faces, dimension);
	let size = cells.len() * dimension * (dimension + 1);
	if values.iter().all(|v| v.abs() < 1e-15) {
		return Ok(vec![0.; size]);
	}
	let count = rows.len() - usize::from(!faces.iter().any(|f| f.outflow));
	let gram = rows[..count]
		.iter()
		.map(|a| rows[..count].iter().map(|b| dot(a, b)).collect())
		.collect();
	let lambda = crate::geometry::bdm::solve(gram, values[..count].to_vec())?;
	let mut lifting: Vec<_> = (0..size)
		.map(|i| {
			rows[..count]
				.iter()
				.zip(&lambda)
				.map(|(r, l)| r[i] * l)
				.sum()
		})
		.collect();
	let ml = mass_apply(cells, dimension, &lifting);
	for q in chart {
		let projection = dot(q, &ml);
		for (l, v) in lifting.iter_mut().zip(q) {
			*l -= projection * v;
		}
	}
	if rows
		.iter()
		.zip(&values)
		.any(|(r, b)| (dot(r, &lifting) - b).abs() > 1e-8)
	{
		return Err(CfdError::Assembly(
			"incompatible or inaccurate prescribed normal lifting",
		));
	}
	Ok(lifting)
}

impl SimplexBdm {
	/// Assemble an explicitly specified simplex mesh and its stationary boundary lifting.
	///
	/// # Errors
	/// Rejects malformed topology, incomplete boundary conditions, unbudgeted meshes,
	/// incompatible prescribed normal flux or failed rank certificates.
	pub fn from_mesh(
		dimension: usize,
		vertices: &[[f64; 3]],
		connectivity: &[Vec<usize>],
		boundaries: &[BoundaryFacet],
		periodic: &[PeriodicFacets],
		viscosity: f64,
	) -> Result<Self, CfdError> {
		if ![2, 3].contains(&dimension)
			|| !viscosity.is_finite()
			|| viscosity < 0.
			|| vertices.iter().flatten().any(|v| !v.is_finite())
			|| connectivity.is_empty()
		{
			return Err(CfdError::InvalidInput("invalid explicit mesh parameters"));
		}
		if connectivity
			.len()
			.checked_mul(dimension * (dimension + 1))
			.is_none_or(|n| n > 768)
		{
			return Err(CfdError::Unsupported(
				"dense full-chart reference limited to 768 local velocity coefficients".into(),
			));
		}
		let mut cells = Vec::new();
		let mut incidence: BTreeMap<Vec<usize>, Vec<(usize, Vec<usize>)>> = BTreeMap::new();
		for (ci, cell) in connectivity.iter().enumerate() {
			if cell.len() != dimension + 1 || cell.iter().any(|&v| v >= vertices.len()) {
				return Err(CfdError::InvalidInput("invalid simplex connectivity"));
			}
			let mut unique = cell.clone();
			unique.sort_unstable();
			unique.dedup();
			if unique.len() != cell.len() {
				return Err(CfdError::InvalidInput("repeated simplex vertex"));
			}
			cells.push(physical_cell(
				cell.iter().map(|&v| vertices[v]).collect(),
				vec![[0; 3]; dimension + 1],
				dimension,
			)?);
			for omitted in 0..=dimension {
				let nodes: Vec<_> = (0..=dimension).filter(|&i| i != omitted).collect();
				let mut key: Vec<_> = nodes.iter().map(|&i| cell[i]).collect();
				key.sort_unstable();
				incidence.entry(key).or_default().push((ci, nodes));
			}
		}
		let mut faces = Vec::new();
		let mut exterior = BTreeMap::new();
		for (key, pair) in incidence {
			if pair.len() == 2 {
				faces.push(make_face(&cells, &pair[0], Some(&pair[1]), dimension, 0)?);
			} else if pair.len() == 1 {
				exterior.insert(key, pair[0].clone());
			} else {
				return Err(CfdError::InvalidInput("nonmanifold simplex facet"));
			}
		}
		for pair in periodic {
			let mut left = pair.left.clone();
			left.sort_unstable();
			let mut right = pair.right.clone();
			right.sort_unstable();
			let l = exterior.remove(&left).ok_or(CfdError::InvalidInput(
				"periodic left facet missing or duplicated",
			))?;
			let r = exterior.remove(&right).ok_or(CfdError::InvalidInput(
				"periodic right facet missing or duplicated",
			))?;
			faces.push(make_face(&cells, &l, Some(&r), dimension, 0)?);
		}
		assign_boundaries(
			&mut faces,
			&mut exterior,
			boundaries,
			&cells,
			connectivity,
			dimension,
		)?;
		if !exterior.is_empty() {
			return Err(CfdError::InvalidInput("unassigned exterior mesh facet"));
		}
		Self::assemble_parts(dimension, viscosity, BoxBoundary::Mixed, cells, faces)
	}

	/// Maximum normal-trace, prescribed boundary and integrated divergence residual.
	///
	/// # Errors
	/// Rejects malformed states.
	pub fn boundary_residual(&self, state: &[f64]) -> Result<f64, CfdError> {
		self.boundary_residual_with_scale(state, 1.)
	}

	/// Maximum constraint residual for the prescribed trace multiplied by `scale`.
	/// # Errors
	/// Rejects malformed state or nonfinite scale.
	pub fn boundary_residual_with_scale(&self, state: &[f64], scale: f64) -> Result<f64, CfdError> {
		let c = self.coefficients_with_boundary_scale(state, scale)?;
		let rows = constraints(&self.cells, &self.faces, self.dimension);
		let values = boundary_values(&self.cells, &self.faces, self.dimension);
		Ok(rows
			.iter()
			.zip(values)
			.map(|(r, b)| (dot(r, &c) - scale * b).abs())
			.fold(0., f64::max))
	}

	/// Physical volume of the polygonal/polyhedral mesh.
	#[must_use]
	pub fn volume(&self) -> f64 {
		self.cells.iter().map(|c| c.volume).sum()
	}
}

impl SimplexBdm {
	/// Integrate physical pressure plus unsymmetrized viscous traction on a named solid
	/// boundary, with sign giving force exerted by the fluid on the solid.
	///
	/// # Errors
	/// Rejects malformed states/pressure or a label without exterior facets.
	pub fn boundary_force(
		&self,
		state: &[f64],
		pressure: &[f64],
		label: &str,
	) -> Result<[f64; 3], CfdError> {
		let c = self.coefficients(state)?;
		if pressure.len() != self.cells.len() || pressure.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::InvalidInput("invalid boundary-traction pressure"));
		}
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		let mut force = [0.; 3];
		let mut found = false;
		for face in self
			.faces
			.iter()
			.filter(|f| f.right.is_none() && f.label == label)
		{
			found = true;
			let cell = &self.cells[face.left];
			for k in 0..self.dimension {
				let grad: Point = std::array::from_fn(|j| {
					(0..nodes)
						.map(|node| {
							c[face.left * local + k * nodes + node] * cell.gradients[node][j]
						})
						.sum()
				});
				force[k] += face.measure
					* (pressure[face.left] * face.normal[k]
						- self.viscosity * dot(&grad, &face.normal));
			}
		}
		if !found || force.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::InvalidInput(
				"boundary label missing or traction overflow",
			));
		}
		Ok(force)
	}
}

/// Admission limits for cellwise pressure probes, independent of caller allocation capacity.
#[derive(Clone, Copy, Debug)]
pub struct PressureProbeLimits {
	/// Number of requested points.
	pub max_points: usize,
	/// Conservative scalar work: pressure validation plus 64 units per point/cell pair.
	pub max_work: usize,
	/// Accessible pressure/point slices, output values and 256 bytes of scalar scratch.
	/// The already prepared mesh and unused capacity in caller buffers are separate.
	pub max_bytes: usize,
}
impl Default for PressureProbeLimits {
	fn default() -> Self {
		Self {
			max_points: 65_536,
			max_work: 100_000_000,
			max_bytes: 8 * 1024 * 1024,
		}
	}
}

impl SimplexBdm {
	/// Batch physical velocity probes while reconstructing the full coefficient vector once.
	///
	/// # Errors
	/// Rejects malformed states and nonfinite/out-of-domain points.
	pub fn sample_velocities(
		&self,
		state: &[f64],
		points: &[[f64; 3]],
	) -> Result<Vec<[f64; 3]>, CfdError> {
		let c = self.coefficients(state)?;
		points
			.iter()
			.map(|&p| self.sample_coefficients(&c, p))
			.collect()
	}

	/// Sample cellwise P0 pressure, averaging incident fluid-cell traces at facets/vertices.
	///
	/// The trace convention is explicit because discontinuous pressure has no unique
	/// point value at interfaces. This bounded physical probe does not perform global
	/// pressure interpolation or claim a continuum boundary-trace error bound.
	/// # Errors
	/// Rejects malformed pressure, nonfinite points and points outside the physical mesh.
	pub fn sample_pressures(
		&self,
		pressure: &[f64],
		points: &[[f64; 3]],
	) -> Result<Vec<f64>, CfdError> {
		self.sample_pressures_with_limits(pressure, points, PressureProbeLimits::default())
	}

	/// Pressure probes with checked work/storage admission before scanning points or allocating.
	///
	/// Uses the same incident-cell trace convention as [`Self::sample_pressures`].
	/// # Errors
	/// Rejects exceeded limits, allocation failure, invalid inputs and arithmetic overflow.
	pub fn sample_pressures_with_limits(
		&self,
		pressure: &[f64],
		points: &[[f64; 3]],
		limits: PressureProbeLimits,
	) -> Result<Vec<f64>, CfdError> {
		let work = points
			.len()
			.checked_mul(self.cells.len())
			.and_then(|n| n.checked_mul(64))
			.and_then(|n| n.checked_add(pressure.len()));
		let bytes = points
			.len()
			.checked_mul(32)
			.and_then(|n| pressure.len().checked_mul(8).and_then(|p| n.checked_add(p)))
			.and_then(|n| n.checked_add(256));
		if points.len() > limits.max_points
			|| work.is_none_or(|n| n > limits.max_work)
			|| bytes.is_none_or(|n| n > limits.max_bytes)
		{
			return Err(CfdError::InvalidInput(
				"pressure probe work or storage budget",
			));
		}
		if pressure.len() != self.cells.len() || pressure.iter().any(|p| !p.is_finite()) {
			return Err(CfdError::InvalidInput("invalid P0 pressure probes"));
		}
		let mut output = Vec::new();
		output
			.try_reserve_exact(points.len())
			.map_err(|_| CfdError::InvalidInput("pressure probe allocation"))?;
		for &point in points {
			if point.iter().any(|v| !v.is_finite())
				|| (self.dimension == 2 && point[2].abs() >= 1e-10)
			{
				return Err(CfdError::InvalidInput("invalid pressure probe location"));
			}
			let mut sum = 0.;
			let mut count = 0_u32;
			for (cell, &p) in self.cells.iter().zip(pressure) {
				let delta = sub(point, cell.vertices[0]);
				if cell.gradients.iter().enumerate().all(|(i, g)| {
					(-1e-10..=1. + 1e-10).contains(&(dot(g, &delta) + f64::from(i == 0)))
				}) {
					sum += p;
					count = count
						.checked_add(1)
						.ok_or(CfdError::InvalidInput("pressure probe cell count"))?;
				}
			}
			if count == 0 || !sum.is_finite() {
				return Err(CfdError::InvalidInput(
					"pressure probe outside mesh or trace overflow",
				));
			}
			output.push(sum / f64::from(count));
		}
		Ok(output)
	}

	/// L2 error of the recovered cellwise P0 pressure against a prescribed analytic gauge.
	///
	/// # Errors
	/// Rejects invalid pressure values or nonfinite analytic data.
	pub fn pressure_error_l2(
		&self,
		pressure: &[f64],
		field: impl Fn([f64; 3]) -> f64,
	) -> Result<f64, CfdError> {
		if pressure.len() != self.cells.len() || pressure.iter().any(|p| !p.is_finite()) {
			return Err(CfdError::InvalidInput("invalid P0 pressure coefficients"));
		}
		let mut error = 0.;
		for (cell, &p) in self.cells.iter().zip(pressure) {
			for (bary, weight) in projection_quadrature(self.dimension) {
				let point = std::array::from_fn(|k| {
					cell.vertices.iter().zip(&bary).map(|(p, l)| p[k] * l).sum()
				});
				let exact = field(point);
				if !exact.is_finite() {
					return Err(CfdError::InvalidInput("nonfinite analytic pressure"));
				}
				error += cell.volume * weight * (p - exact).powi(2);
			}
		}
		if !error.is_finite() {
			return Err(CfdError::InvalidInput("pressure error overflow"));
		}
		Ok(error.sqrt())
	}

	/// Physical gradient dissipation nu times the elementwise squared velocity gradient.
	/// SIP jump/consistency dissipation is not included in this continuum observable.
	///
	/// # Errors
	/// Rejects malformed states or overflow.
	pub fn gradient_dissipation(&self, state: &[f64]) -> Result<f64, CfdError> {
		let c = self.coefficients(state)?;
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		let mut result = 0.;
		for (ci, cell) in self.cells.iter().enumerate() {
			for k in 0..self.dimension {
				for j in 0..self.dimension {
					let derivative = (0..nodes)
						.map(|node| c[ci * local + k * nodes + node] * cell.gradients[node][j])
						.sum::<f64>();
					result += self.viscosity * cell.volume * derivative * derivative;
				}
			}
		}
		if !result.is_finite() {
			return Err(CfdError::InvalidInput("gradient dissipation overflow"));
		}
		Ok(result)
	}
}

pub(super) fn assign_boundaries(
	faces: &mut Vec<Face>,
	exterior: &mut BTreeMap<Vec<usize>, FacetIncidence>,
	boundaries: &[BoundaryFacet],
	cells: &[Cell],
	connectivity: &[Vec<usize>],
	dimension: usize,
) -> Result<(), CfdError> {
	for boundary in boundaries {
		let mut key = boundary.vertices.clone();
		key.sort_unstable();
		let incidence = exterior.remove(&key).ok_or(CfdError::InvalidInput(
			"prescribed facet missing or duplicated",
		))?;
		let mut face = make_face(cells, &incidence, None, dimension, 0)?;
		face.lid = false;
		face.label.clone_from(&boundary.label);
		if let Some(values) = &boundary.velocity {
			if values.len() != dimension || values.iter().flatten().any(|v| !v.is_finite()) {
				return Err(CfdError::InvalidInput("invalid prescribed facet velocity"));
			}
			let ordered: Result<Vec<_>, _> = face
				.left_nodes
				.iter()
				.map(|&node| {
					boundary
						.vertices
						.iter()
						.position(|&id| id == connectivity[incidence.0][node])
						.map(|i| values[i])
						.ok_or(CfdError::InvalidInput("facet trace mapping failed"))
				})
				.collect();
			face.prescribed = Some(ordered?);
		} else {
			face.prescribed = None;
			face.outflow = true;
		}
		faces.push(face);
	}
	Ok(())
}
