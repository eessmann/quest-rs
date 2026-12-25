//! Simplex mesh cells, faces, boundary kinds and topology construction.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::manual_midpoint
)]

use crate::{CfdError, geometry::box_geometry::BoxGeometry};
use std::collections::BTreeMap;

pub(super) type Point = [f64; 3];
pub(super) type GridPoint = [u32; 3];
pub(super) type FacetIncidence = (usize, Vec<usize>);
type PeriodicIncidences = BTreeMap<(usize, Vec<GridPoint>), Vec<FacetIncidence>>;

/// Physical conditions on the exterior of the box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BoxBoundary {
	/// Identify opposite faces in every physical direction.
	Periodic,
	/// Explicit mixed boundary facets, including stationary normal lifting and natural outflow.
	Mixed,
	/// No penetration everywhere, with SIP imposition of a tangential x-directed lid at y=L.
	Cavity {
		/// Lid speed; zero gives a stationary no-slip box.
		lid_speed: f64,
	},
}

#[derive(Clone, Debug)]
pub struct Cell {
	pub(crate) vertices: Vec<Point>,
	pub(crate) grid: Vec<GridPoint>,
	pub(crate) gradients: Vec<Point>,
	pub(crate) volume: f64,
}

#[derive(Clone, Debug)]
pub struct Face {
	pub(crate) left: usize,
	pub(crate) right: Option<usize>,
	pub(crate) left_nodes: Vec<usize>,
	pub(crate) right_nodes: Vec<usize>,
	pub(crate) normal: Point,
	pub(crate) measure: f64,
	pub(crate) lid: bool,
	pub(crate) prescribed: Option<Vec<Point>>,
	pub(crate) outflow: bool,
	pub(crate) label: String,
}

pub(super) fn dot(a: &[f64], b: &[f64]) -> f64 {
	a.iter().zip(b).map(|(x, y)| x * y).sum()
}
pub(super) fn sub(a: Point, b: Point) -> Point {
	std::array::from_fn(|k| a[k] - b[k])
}
pub(super) fn cross(a: Point, b: Point) -> Point {
	[
		a[1] * b[2] - a[2] * b[1],
		a[2] * b[0] - a[0] * b[2],
		a[0] * b[1] - a[1] * b[0],
	]
}
pub(super) fn centroid(points: &[Point]) -> Point {
	let scale = match points.len() {
		2 => 0.5,
		3 => 1. / 3.,
		4 => 0.25,
		_ => 0.,
	};
	std::array::from_fn(|k| points.iter().map(|p| p[k]).sum::<f64>() * scale)
}

fn cell(grid: Vec<GridPoint>, scale: f64, dimension: usize) -> Result<Cell, CfdError> {
	let vertices: Vec<Point> = grid
		.iter()
		.map(|p| p.map(|v| f64::from(v) * scale))
		.collect();
	physical_cell(vertices, grid, dimension)
}

pub fn physical_cell(
	vertices: Vec<Point>,
	grid: Vec<GridPoint>,
	dimension: usize,
) -> Result<Cell, CfdError> {
	let e1 = sub(vertices[1], vertices[0]);
	let e2 = sub(vertices[2], vertices[0]);
	let mut gradients = vec![[0.; 3]; dimension + 1];
	let volume;
	if dimension == 2 {
		let det = e1[0] * e2[1] - e1[1] * e2[0];
		volume = det.abs() * 0.5;
		gradients[1] = [e2[1] / det, -e2[0] / det, 0.];
		gradients[2] = [-e1[1] / det, e1[0] / det, 0.];
	} else {
		let e3 = sub(vertices[3], vertices[0]);
		let det = dot(&e1, &cross(e2, e3));
		volume = det.abs() / 6.;
		gradients[1] = cross(e2, e3).map(|v| v / det);
		gradients[2] = cross(e3, e1).map(|v| v / det);
		gradients[3] = cross(e1, e2).map(|v| v / det);
	}
	if !volume.is_finite() || volume <= 0. || gradients.iter().flatten().any(|v| !v.is_finite()) {
		return Err(CfdError::Assembly("degenerate simplex geometry"));
	}
	gradients[0] = std::array::from_fn(|k| -gradients.iter().skip(1).map(|g| g[k]).sum::<f64>());
	Ok(Cell {
		vertices,
		grid,
		gradients,
		volume,
	})
}

/// Triangulate an admitted box, with the lid's prescribed tangential trace on its facets.
pub fn mesh(geometry: BoxGeometry) -> Result<(Vec<Cell>, Vec<Face>), CfdError> {
	let dimension = geometry.dimension();
	let n = geometry.subdivisions();
	let mut cells = Vec::new();
	let permutations: &[&[usize]] = if dimension == 2 {
		&[&[0, 1], &[1, 0]]
	} else {
		&[
			&[0, 1, 2],
			&[0, 2, 1],
			&[1, 0, 2],
			&[1, 2, 0],
			&[2, 0, 1],
			&[2, 1, 0],
		]
	};
	let z_count = if dimension == 2 { 1 } else { n };
	for z in 0..z_count {
		for y in 0..n {
			for x in 0..n {
				for axes in permutations {
					let mut p = [x, y, z];
					let mut points = vec![p];
					for &axis in *axes {
						p[axis] += 1;
						points.push(p);
					}
					cells.push(cell(points, geometry.extent() / f64::from(n), dimension)?);
				}
			}
		}
	}
	let mut internal: BTreeMap<Vec<GridPoint>, Vec<(usize, Vec<usize>)>> = BTreeMap::new();
	for (ci, c) in cells.iter().enumerate() {
		for omitted in 0..=dimension {
			let nodes: Vec<_> = (0..=dimension).filter(|&i| i != omitted).collect();
			let mut key: Vec<_> = nodes.iter().map(|&i| c.grid[i]).collect();
			key.sort_unstable();
			internal.entry(key).or_default().push((ci, nodes));
		}
	}
	let mut faces = Vec::new();
	let mut periodic: PeriodicIncidences = BTreeMap::new();
	for pair in internal.into_values() {
		if pair.len() == 2 {
			faces.push(make_face(&cells, &pair[0], Some(&pair[1]), dimension, n)?);
		} else {
			let (ci, nodes) = &pair[0];
			if geometry.is_periodic() {
				let axis = (0..dimension)
					.find(|&axis| {
						nodes.iter().all(|&i| cells[*ci].grid[i][axis] == 0)
							|| nodes.iter().all(|&i| cells[*ci].grid[i][axis] == n)
					})
					.ok_or(CfdError::Assembly("box boundary facet lacks axis"))?;
				let mut key: Vec<_> = nodes
					.iter()
					.map(|&i| {
						let mut p = cells[*ci].grid[i];
						p[axis] = 0;
						p
					})
					.collect();
				key.sort_unstable();
				periodic
					.entry((axis, key))
					.or_default()
					.push(pair[0].clone());
			} else {
				faces.push(make_face(&cells, &pair[0], None, dimension, n)?);
			}
		}
	}
	for pair in periodic.into_values() {
		if pair.len() != 2 {
			return Err(CfdError::Assembly("unmatched periodic facet"));
		}
		faces.push(make_face(&cells, &pair[0], Some(&pair[1]), dimension, n)?);
	}
	if let BoxBoundary::Cavity { lid_speed } = geometry.boundary() {
		for face in &mut faces {
			if face.lid {
				face.prescribed = Some(vec![[lid_speed, 0., 0.]; dimension]);
			}
		}
	}
	Ok((cells, faces))
}

pub fn make_face(
	cells: &[Cell],
	left: &(usize, Vec<usize>),
	right: Option<&(usize, Vec<usize>)>,
	dimension: usize,
	n: u32,
) -> Result<Face, CfdError> {
	let vertices: Vec<_> = left.1.iter().map(|&i| cells[left.0].vertices[i]).collect();
	let edge = sub(vertices[1], vertices[0]);
	let mut normal = if dimension == 2 {
		[edge[1], -edge[0], 0.]
	} else {
		cross(edge, sub(vertices[2], vertices[0]))
	};
	let norm = dot(&normal, &normal).sqrt();
	let measure = if dimension == 2 { norm } else { norm * 0.5 };
	normal = normal.map(|v| v / norm);
	if dot(
		&normal,
		&sub(centroid(&vertices), centroid(&cells[left.0].vertices)),
	) < 0.
	{
		normal = normal.map(|v| -v);
	}
	let right_nodes = if let Some(right) = right {
		let rv: Vec<_> = right
			.1
			.iter()
			.map(|&i| cells[right.0].vertices[i])
			.collect();
		let translation = sub(centroid(&rv), centroid(&vertices));
		let mut mapping = Vec::new();
		for &i in &left.1 {
			let p = cells[left.0].vertices[i];
			let j = right
				.1
				.iter()
				.find(|&&j| {
					sub(sub(cells[right.0].vertices[j], p), translation)
						.iter()
						.all(|x| x.abs() < 1e-10)
				})
				.copied()
				.ok_or(CfdError::Assembly("facet vertex correspondence failed"))?;
			mapping.push(j);
		}
		mapping
	} else {
		Vec::new()
	};
	let lid = right.is_none() && left.1.iter().all(|&i| cells[left.0].grid[i][1] == n);
	Ok(Face {
		left: left.0,
		right: right.map(|r| r.0),
		left_nodes: left.1.clone(),
		right_nodes,
		normal,
		measure,
		lid,
		prescribed: right.is_none().then(|| vec![[0.; 3]; dimension]),
		outflow: false,
		label: String::new(),
	})
}
