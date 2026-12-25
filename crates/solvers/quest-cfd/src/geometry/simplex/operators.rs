//! BDM1/P0 mass, constraint chart, SIP operators and `PhysicalModel` implementation.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::manual_midpoint
)]

use super::{
	boundary::boundary_lifting,
	mesh::{BoxBoundary, Cell, Face, Point, dot, mesh},
	pressure::projection_quadrature,
};
use crate::{
	CfdError,
	cases::physical_model::{PhysicalModel, bdm_work_per_step},
	geometry::{bdm::AssemblyDiagnostics, box_geometry::BoxGeometry},
};

/// Full BDM1/P0 ODE with all independent modes retained on a small box mesh.
///
/// The dense chart is deliberately limited to 768 local coefficients. This is a
/// verification/reference implementation, not the distributed large-mesh path.
#[derive(Clone, Debug)]
pub struct SimplexBdm {
	pub(super) dimension: usize,
	pub(super) viscosity: f64,
	pub(super) boundary: BoxBoundary,
	pub(super) cells: Vec<Cell>,
	pub(super) faces: Vec<Face>,
	pub(super) chart: Vec<Vec<f64>>,
	pub(super) sip: Vec<Vec<f64>>,
	pub(super) boundary_force: Vec<f64>,
	pub(super) lifting: Vec<f64>,
	pub(super) diagnostics: AssemblyDiagnostics,
}

impl SimplexBdm {
	/// Actual retained Vec/String capacities of the complete bounded physical source.
	/// Includes geometry, chart, dense viscosity, lifting and boundary payloads;
	/// excludes allocator/operating-system metadata and transient query storage.
	/// # Errors
	/// Rejects checked capacity-byte overflow.
	pub fn retained_bytes(&self) -> Result<usize, CfdError> {
		fn payload<T>(values: &Vec<T>) -> Result<usize, CfdError> {
			values
				.capacity()
				.checked_mul(size_of::<T>())
				.ok_or(CfdError::InvalidInput("simplex retained capacity overflow"))
		}
		let mut bytes = size_of::<Self>();
		let mut charge = |n: usize| -> Result<(), CfdError> {
			bytes = bytes
				.checked_add(n)
				.ok_or(CfdError::InvalidInput("simplex retained capacity overflow"))?;
			Ok(())
		};
		for rows in [&self.chart, &self.sip] {
			charge(payload(rows)?)?;
			for row in rows {
				charge(payload(row)?)?;
			}
		}
		charge(payload(&self.boundary_force)?)?;
		charge(payload(&self.lifting)?)?;
		charge(payload(&self.cells)?)?;
		for cell in &self.cells {
			charge(payload(&cell.vertices)?)?;
			charge(payload(&cell.grid)?)?;
			charge(payload(&cell.gradients)?)?;
		}
		charge(payload(&self.faces)?)?;
		for face in &self.faces {
			charge(payload(&face.left_nodes)?)?;
			charge(payload(&face.right_nodes)?)?;
			charge(face.label.capacity())?;
			if let Some(values) = &face.prescribed {
				charge(payload(values)?)?;
			}
		}
		Ok(bytes)
	}
}

pub(super) fn mass_apply(cells: &[Cell], dimension: usize, x: &[f64]) -> Vec<f64> {
	let nodes = dimension + 1;
	let local = dimension * nodes;
	let denominator = if dimension == 2 { 12. } else { 20. };
	let mut result = vec![0.; x.len()];
	for (cell, c) in cells.iter().enumerate() {
		for component in 0..dimension {
			let offset = cell * local + component * nodes;
			let sum = x[offset..offset + nodes].iter().sum::<f64>();
			for node in 0..nodes {
				result[offset + node] = c.volume / denominator * (sum + x[offset + node]);
			}
		}
	}
	result
}

pub(super) fn constraints(cells: &[Cell], faces: &[Face], dimension: usize) -> Vec<Vec<f64>> {
	let nodes = dimension + 1;
	let local = dimension * nodes;
	let size = cells.len() * local;
	let mut rows = Vec::new();
	for face in faces {
		if face.outflow {
			continue;
		}
		for (point, &ln) in face.left_nodes.iter().enumerate() {
			let mut row = vec![0.; size];
			for k in 0..dimension {
				row[face.left * local + k * nodes + ln] = face.normal[k];
				if let Some(right) = face.right {
					row[right * local + k * nodes + face.right_nodes[point]] -= face.normal[k];
				}
			}
			rows.push(row);
		}
	}
	for (ci, c) in cells.iter().enumerate() {
		let mut row = vec![0.; size];
		for k in 0..dimension {
			for node in 0..nodes {
				row[ci * local + k * nodes + node] = c.volume * c.gradients[node][k];
			}
		}
		rows.push(row);
	}
	rows
}

pub(super) fn chart(
	rows: &[Vec<f64>],
	cells: &[Cell],
	dimension: usize,
) -> Result<Vec<Vec<f64>>, CfdError> {
	let size = cells.len() * dimension * (dimension + 1);
	let mut rref = rows.to_vec();
	let mut pivots = Vec::new();
	for col in 0..size {
		let rank = pivots.len();
		let Some(row) =
			(rank..rref.len()).max_by(|&i, &j| rref[i][col].abs().total_cmp(&rref[j][col].abs()))
		else {
			break;
		};
		if rref[row][col].abs() < 1e-10 {
			continue;
		}
		rref.swap(rank, row);
		let scale = rref[rank][col];
		for value in &mut rref[rank] {
			*value /= scale;
		}
		let pivot = rref[rank].clone();
		for (i, r) in rref.iter_mut().enumerate() {
			if i != rank {
				let f = r[col];
				for (v, p) in r.iter_mut().zip(&pivot) {
					*v -= f * p;
				}
			}
		}
		pivots.push(col);
	}
	let mut chart: Vec<Vec<f64>> = Vec::new();
	let mut mass_chart: Vec<Vec<f64>> = Vec::new();
	for free in (0..size).filter(|i| !pivots.contains(i)) {
		let mut q = vec![0.; size];
		q[free] = 1.;
		for (row, &pivot) in pivots.iter().enumerate() {
			q[pivot] = -rref[row][free];
		}
		for _ in 0..2 {
			for (old, mold) in chart.iter().zip(&mass_chart) {
				let f = dot(mold, &q);
				for (v, p) in q.iter_mut().zip(old) {
					*v -= f * p;
				}
			}
		}
		let mq = mass_apply(cells, dimension, &q);
		let norm = dot(&q, &mq).sqrt();
		if !norm.is_finite() || norm < 1e-12 {
			return Err(CfdError::Assembly("singular full simplex chart"));
		}
		for v in &mut q {
			*v /= norm;
		}
		mass_chart.push(mq.iter().map(|v| v / norm).collect());
		chart.push(q);
	}
	if chart.is_empty() {
		return Err(CfdError::Assembly("mesh has no independent velocity modes"));
	}
	Ok(chart)
}

pub(super) fn volume_quadrature(dimension: usize) -> Vec<(Vec<f64>, f64)> {
	if dimension == 2 {
		vec![
			(vec![2. / 3., 1. / 6., 1. / 6.], 1. / 3.),
			(vec![1. / 6., 2. / 3., 1. / 6.], 1. / 3.),
			(vec![1. / 6., 1. / 6., 2. / 3.], 1. / 3.),
		]
	} else {
		let a = (5. + 3. * 5_f64.sqrt()) / 20.;
		let b = (5. - 5_f64.sqrt()) / 20.;
		(0..4)
			.map(|j| ((0..4).map(|i| if i == j { a } else { b }).collect(), 0.25))
			.collect()
	}
}

pub(super) fn face_quadrature(dimension: usize) -> Vec<(Vec<f64>, f64)> {
	if dimension == 2 {
		let a = 0.5 - 0.5 / 3_f64.sqrt();
		vec![(vec![a, 1. - a], 0.5), (vec![1. - a, a], 0.5)]
	} else {
		vec![
			(vec![1. / 3.; 3], -27. / 48.),
			(vec![0.6, 0.2, 0.2], 25. / 48.),
			(vec![0.2, 0.6, 0.2], 25. / 48.),
			(vec![0.2, 0.2, 0.6], 25. / 48.),
		]
	}
}

pub(super) fn face_basis(
	face: &Face,
	bary: &[f64],
	dimension: usize,
) -> Vec<(usize, usize, f64, Point)> {
	let nodes = dimension + 1;
	let local = dimension * nodes;
	let mut basis = Vec::new();
	for (cell, face_nodes, sign) in [
		(Some(face.left), &face.left_nodes, 1.),
		(face.right, &face.right_nodes, -1.),
	] {
		if let Some(cell) = cell {
			for component in 0..dimension {
				for node in 0..nodes {
					let value = face_nodes
						.iter()
						.position(|&i| i == node)
						.map_or(0., |i| bary[i]);
					basis.push((
						cell * local + component * nodes + node,
						component,
						sign * value,
						[0.; 3],
					));
				}
			}
		}
	}
	basis
}

pub(super) fn operators(
	cells: &[Cell],
	faces: &[Face],
	dimension: usize,
) -> (Vec<Vec<f64>>, Vec<f64>) {
	let nodes = dimension + 1;
	let local = dimension * nodes;
	let size = cells.len() * local;
	let mut sip = vec![vec![0.; size]; size];
	let mut force = vec![0.; size];
	for (ci, c) in cells.iter().enumerate() {
		for component in 0..dimension {
			for i in 0..nodes {
				for j in 0..nodes {
					sip[ci * local + component * nodes + i][ci * local + component * nodes + j] +=
						c.volume * dot(&c.gradients[i], &c.gradients[j]);
				}
			}
		}
	}
	for face in faces {
		if face.outflow {
			continue;
		}
		let df = if dimension == 2 { 2. } else { 3. };
		let min_volume = face.right.map_or(cells[face.left].volume, |r| {
			cells[r].volume.min(cells[face.left].volume)
		});
		let penalty = 40. * face.measure / (df * min_volume);
		let average = if face.right.is_some() { 0.5 } else { 1. };
		for (bary, weight) in face_quadrature(dimension) {
			let basis = face_basis(face, &bary, dimension);
			for &(i, component, ji, _) in &basis {
				let dni = average * dot(&cells[i / local].gradients[i % nodes], &face.normal);
				for &(j, cj, jj, _) in &basis {
					if component == cj {
						let dnj =
							average * dot(&cells[j / local].gradients[j % nodes], &face.normal);
						sip[i][j] +=
							face.measure * weight * (-dni * jj - dnj * ji + penalty * ji * jj);
					}
				}
				if let Some(values) = &face.prescribed {
					let prescribed = values
						.iter()
						.zip(&bary)
						.map(|(v, l)| v[component] * l)
						.sum::<f64>();
					force[i] += face.measure * weight * (-dni + penalty * ji) * prescribed;
				}
			}
		}
	}
	(sip, force)
}

impl SimplexBdm {
	/// Assemble the full BDM1/P0 DG system on a uniformly triangulated square/cube.
	///
	/// # Errors
	/// Rejects an invalid viscosity, more than 768 local coefficients, or a failed
	/// rank/mass/continuity certificate. No mode truncation is performed.
	pub fn box_mesh(geometry: BoxGeometry, viscosity: f64) -> Result<Self, CfdError> {
		if !viscosity.is_finite() || viscosity < 0. {
			return Err(CfdError::InvalidInput("invalid simplex box viscosity"));
		}
		if geometry.chart_dimensions(1)?.0 > 768 {
			return Err(CfdError::Unsupported(
				"dense full-chart reference limited to 768 local velocity coefficients".into(),
			));
		}
		let (cells, faces) = mesh(geometry)?;
		Self::assemble_parts(
			geometry.dimension(),
			viscosity,
			geometry.boundary(),
			cells,
			faces,
		)
	}

	pub(super) fn assemble_parts(
		dimension: usize,
		viscosity: f64,
		boundary: BoxBoundary,
		cells: Vec<Cell>,
		faces: Vec<Face>,
	) -> Result<Self, CfdError> {
		let rows = constraints(&cells, &faces, dimension);
		let chart = chart(&rows, &cells, dimension)?;
		let size = cells.len() * dimension * (dimension + 1);
		let constraint_residual = rows
			.iter()
			.flat_map(|c| chart.iter().map(move |q| dot(c, q).abs()))
			.fold(0., f64::max);
		let mut mass_orthogonality_residual = 0_f64;
		for (j, q) in chart.iter().enumerate() {
			let mq = mass_apply(&cells, dimension, q);
			for (i, p) in chart.iter().enumerate() {
				mass_orthogonality_residual =
					mass_orthogonality_residual.max((dot(p, &mq) - f64::from(i == j)).abs());
			}
		}
		if constraint_residual > 1e-8 || mass_orthogonality_residual > 1e-10 {
			return Err(CfdError::Assembly("full simplex chart certificate failed"));
		}
		let diagnostics = AssemblyDiagnostics {
			local_velocity_dimension: size,
			constraint_rank: size - chart.len(),
			independent_dimension: chart.len(),
			constraint_residual,
			mass_orthogonality_residual,
		};
		let (sip, boundary_force) = operators(&cells, &faces, dimension);
		let lifting = boundary_lifting(&cells, &faces, dimension, &rows, &chart)?;
		Ok(Self {
			dimension,
			viscosity,
			boundary,
			cells,
			faces,
			chart,
			sip,
			boundary_force,
			lifting,
			diagnostics,
		})
	}

	/// Physical space dimension.
	#[must_use]
	pub const fn physical_dimension(&self) -> usize {
		self.dimension
	}
	/// Complete assembly certificate.
	#[must_use]
	pub const fn diagnostics(&self) -> &AssemblyDiagnostics {
		&self.diagnostics
	}
	/// Number of simplices.
	#[must_use]
	pub const fn cell_count(&self) -> usize {
		self.cells.len()
	}
	/// The physical box boundary contract.
	#[must_use]
	pub const fn boundary(&self) -> BoxBoundary {
		self.boundary
	}

	/// Recover all local nodal velocity coefficients from complete mass coordinates.
	///
	/// # Errors
	/// Rejects malformed/nonfinite states or numerical overflow.
	pub fn coefficients(&self, state: &[f64]) -> Result<Vec<f64>, CfdError> {
		self.coefficients_with_boundary_scale(state, 1.)
	}

	/// Reconstruct `u = Q a + g l` for a scalar time-dependent prescribed trace.
	/// Every homogeneous coordinate and the original minimum-mass lifting is retained.
	/// # Errors
	/// Rejects invalid states, nonfinite scale or numerical overflow.
	pub fn coefficients_with_boundary_scale(
		&self,
		state: &[f64],
		scale: f64,
	) -> Result<Vec<f64>, CfdError> {
		if state.len() != self.dimension()
			|| state.iter().any(|v| !v.is_finite())
			|| !scale.is_finite()
		{
			return Err(CfdError::InvalidInput("invalid full simplex state"));
		}
		let c: Vec<_> = (0..self.diagnostics.local_velocity_dimension)
			.map(|i| {
				self.chart
					.iter()
					.zip(state)
					.map(|(q, s)| q[i] * s)
					.sum::<f64>()
					+ scale * self.lifting[i]
			})
			.collect();
		if c.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::InvalidInput("simplex coefficient overflow"));
		}
		Ok(c)
	}

	/// Full constrained L2 projection of an analytic velocity into the mass chart.
	/// Uses fourth-order tensor Gauss quadrature under a Duffy map; nonpolynomial inputs still require mesh refinement.
	///
	/// # Errors
	/// Rejects a velocity callback producing nonfinite values.
	pub fn project_velocity(&self, field: impl Fn(Point) -> Point) -> Result<Vec<f64>, CfdError> {
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		let mut load = vec![0.; self.diagnostics.local_velocity_dimension];
		for (ci, c) in self.cells.iter().enumerate() {
			for (bary, weight) in projection_quadrature(self.dimension) {
				let point = std::array::from_fn(|k| {
					c.vertices.iter().zip(&bary).map(|(p, l)| p[k] * l).sum()
				});
				let velocity = field(point);
				if velocity.iter().any(|v| !v.is_finite()) {
					return Err(CfdError::InvalidInput("nonfinite analytic velocity"));
				}
				for component in 0..self.dimension {
					for node in 0..nodes {
						load[ci * local + component * nodes + node] +=
							c.volume * weight * velocity[component] * bary[node];
					}
				}
			}
		}
		let state: Vec<_> = self.chart.iter().map(|q| dot(q, &load)).collect();
		if state.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::InvalidInput("projected velocity overflow"));
		}
		Ok(state)
	}

	/// Evaluate `a' = Q^T (r(Qa+g l,g) - M l g')`.
	///
	/// The scalar multiplies every prescribed trace, including tangential SIP
	/// data. The lifting derivative is retained explicitly even when its mass
	/// projection is zero to roundoff. Geometry and constraint rank are fixed.
	/// # Errors
	/// Rejects invalid state/scale/rate or nonfinite drift.
	pub fn drift_with_boundary_scale(
		&self,
		state: &[f64],
		scale: f64,
		rate: f64,
	) -> Result<Vec<f64>, CfdError> {
		if !rate.is_finite() {
			return Err(CfdError::InvalidInput("nonfinite boundary derivative"));
		}
		let c = self.coefficients_with_boundary_scale(state, scale)?;
		let mut force = self.force(&c, scale);
		let mass_lifting = mass_apply(&self.cells, self.dimension, &self.lifting);
		for (f, l) in force.iter_mut().zip(mass_lifting) {
			*f -= rate * l;
		}
		let result: Vec<_> = self.chart.iter().map(|q| dot(q, &force)).collect();
		if result.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::InvalidInput("simplex drift overflow"));
		}
		Ok(result)
	}

	pub(super) fn force(&self, c: &[f64], boundary_scale: f64) -> Vec<f64> {
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		let mut force: Vec<_> = self
			.sip
			.iter()
			.zip(&self.boundary_force)
			.map(|(row, b)| self.viscosity * (boundary_scale * b - dot(row, c)))
			.collect();
		for (ci, cell) in self.cells.iter().enumerate() {
			for (bary, weight) in volume_quadrature(self.dimension) {
				let u: Point = std::array::from_fn(|k| {
					if k < self.dimension {
						(0..nodes)
							.map(|node| c[ci * local + k * nodes + node] * bary[node])
							.sum()
					} else {
						0.
					}
				});
				for component in 0..self.dimension {
					for node in 0..nodes {
						force[ci * local + component * nodes + node] +=
							cell.volume * weight * u[component] * dot(&u, &cell.gradients[node]);
					}
				}
			}
		}
		for face in &self.faces {
			if let Some(right) = face.right {
				for (bary, weight) in face_quadrature(self.dimension) {
					let ul: Point = std::array::from_fn(|k| {
						if k < self.dimension {
							face.left_nodes
								.iter()
								.zip(&bary)
								.map(|(&node, l)| c[face.left * local + k * nodes + node] * l)
								.sum()
						} else {
							0.
						}
					});
					let ur: Point = std::array::from_fn(|k| {
						if k < self.dimension {
							face.right_nodes
								.iter()
								.zip(&bary)
								.map(|(&node, l)| c[right * local + k * nodes + node] * l)
								.sum()
						} else {
							0.
						}
					});
					let un = dot(&ul, &face.normal);
					for (i, component, jump, _) in face_basis(face, &bary, self.dimension) {
						force[i] -= face.measure
							* weight
							* un
							* 0.5
							* (ul[component] + ur[component])
							* jump;
					}
				}
			}
		}
		for face in &self.faces {
			if face.right.is_none() {
				for (bary, weight) in face_quadrature(self.dimension) {
					let u: Point = std::array::from_fn(|k| {
						if k < self.dimension {
							face.left_nodes
								.iter()
								.zip(&bary)
								.map(|(&node, l)| c[face.left * local + k * nodes + node] * l)
								.sum()
						} else {
							0.
						}
					});
					let un = dot(&u, &face.normal);
					// Central prescribed trace: a smooth quadratic drift without sign switches.
					let exterior = face.prescribed.as_ref().map_or(u, |values| {
						std::array::from_fn(|k| {
							0.5 * (u[k]
								+ boundary_scale
									* values.iter().zip(&bary).map(|(v, l)| v[k] * l).sum::<f64>())
						})
					});
					for (i, k, trace, _) in face_basis(face, &bary, self.dimension) {
						force[i] -= face.measure * weight * un * exterior[k] * trace;
					}
				}
			}
		}

		force
	}

	/// Maximum pointwise cell divergence of a complete chart velocity.
	///
	/// # Errors
	/// Rejects malformed states.
	pub fn divergence_residual(&self, state: &[f64]) -> Result<f64, CfdError> {
		let c = self.coefficients(state)?;
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		Ok(self
			.cells
			.iter()
			.enumerate()
			.map(|(ci, cell)| {
				(0..self.dimension)
					.flat_map(|k| (0..nodes).map(move |node| (k, node)))
					.map(|(k, node)| c[ci * local + k * nodes + node] * cell.gradients[node][k])
					.sum::<f64>()
					.abs()
			})
			.fold(0., f64::max))
	}
}

impl PhysicalModel for SimplexBdm {
	fn dimension(&self) -> usize {
		self.chart.len()
	}
	/// Complete nonlinear conservative central-flux convection plus SIP viscosity and lid forcing.
	fn drift(&self, state: &[f64]) -> Result<Vec<f64>, CfdError> {
		self.drift_with_boundary_scale(state, 1., 0.)
	}
	/// Integrated kinetic energy, not divided by domain volume.
	fn energy(&self, state: &[f64]) -> Result<f64, CfdError> {
		let c = self.coefficients(state)?;
		let energy = 0.5 * dot(&c, &mass_apply(&self.cells, self.dimension, &c));
		if !energy.is_finite() {
			return Err(CfdError::InvalidInput("simplex energy overflow"));
		}
		Ok(energy)
	}
	fn accept(&self, state: &[f64]) -> Result<(), CfdError> {
		self.coefficients(state).map(drop)
	}
	fn work_per_step(&self) -> Result<usize, CfdError> {
		let samples = self.cells.len() * volume_quadrature(self.dimension).len()
			+ self.faces.len() * face_quadrature(self.dimension).len();
		bdm_work_per_step(
			self.diagnostics.local_velocity_dimension,
			samples,
			self.dimension * (self.dimension + 1),
		)
	}
}
