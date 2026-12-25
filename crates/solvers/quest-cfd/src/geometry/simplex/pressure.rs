//! P0 pressure and normal-trace constraint multiplier recovery on simplex meshes.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::manual_midpoint
)]

use super::{
	mesh::{Point, dot, sub},
	operators::{SimplexBdm, constraints, mass_apply},
};
use crate::CfdError;

pub(super) fn projection_quadrature(dimension: usize) -> Vec<(Vec<f64>, f64)> {
	let gauss = [
		(0.069_431_844_202_973_71, 0.173_927_422_568_726_93),
		(0.330_009_478_207_571_87, 0.326_072_577_431_273_07),
		(0.669_990_521_792_428_1, 0.326_072_577_431_273_07),
		(0.930_568_155_797_026_2, 0.173_927_422_568_726_93),
	];
	let mut quadrature = Vec::new();
	for (r, wr) in gauss {
		for (s, ws) in gauss {
			if dimension == 2 {
				quadrature.push((vec![1. - r, r * (1. - s), r * s], 2. * r * wr * ws));
			} else {
				for (t, wt) in gauss {
					quadrature.push((
						vec![1. - r, r * (1. - s), r * s * (1. - t), r * s * t],
						6. * r * r * s * wr * ws * wt,
					));
				}
			}
		}
	}
	quadrature
}

/// Full momentum/continuity and pressure gauge evidence on a box mesh.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SimplexPressureRecovery {
	/// One P0 pressure per cell, in the volume-weighted zero-mean gauge.
	pub cell_pressure: Vec<f64>,
	/// Mean-zero on closed/periodic domains; natural-outflow traction fixes pressure on open domains.
	pub gauge: String,
	/// Hybrid normal-trace constraint multipliers, in face-vertex order.
	pub normal_multipliers: Vec<f64>,
	/// Infinity norm of the full local momentum residual.
	pub momentum_residual: f64,
	/// Infinity norm of cellwise pointwise divergence.
	pub continuity_residual: f64,
	/// Absolute mean-pressure gauge residual on closed domains; zero when outflow fixes the gauge.
	pub pressure_mean_residual: f64,
}

impl SimplexBdm {
	/// Evaluate the DG velocity at a physical point. At interfaces the first containing
	/// cell supplies the trace, because tangential DG traces need not agree.
	///
	/// # Errors
	/// Rejects malformed states, nonfinite points or points outside the mesh.
	pub fn sample_velocity(&self, state: &[f64], point: Point) -> Result<Point, CfdError> {
		let c = self.coefficients(state)?;
		self.sample_coefficients(&c, point)
	}

	pub(super) fn sample_coefficients(&self, c: &[f64], point: Point) -> Result<Point, CfdError> {
		if point.iter().any(|v| !v.is_finite()) {
			return Err(CfdError::InvalidInput("nonfinite velocity probe"));
		}
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		for (ci, cell) in self.cells.iter().enumerate() {
			let delta = sub(point, cell.vertices[0]);
			let bary: Vec<_> = cell
				.gradients
				.iter()
				.enumerate()
				.map(|(i, g)| dot(g, &delta) + f64::from(i == 0))
				.collect();
			if bary.iter().all(|&l| (-1e-10..=1. + 1e-10).contains(&l))
				&& (self.dimension == 3 || point[2].abs() < 1e-10)
			{
				return Ok(std::array::from_fn(|k| {
					if k < self.dimension {
						(0..nodes)
							.map(|node| c[ci * local + k * nodes + node] * bary[node])
							.sum()
					} else {
						0.
					}
				}));
			}
		}
		Err(CfdError::InvalidInput(
			"velocity probe lies outside the box",
		))
	}

	/// L2 velocity error integrated independently with tensor Gauss/Duffy quadrature.
	///
	/// # Errors
	/// Rejects malformed states or nonfinite analytic values.
	pub fn velocity_error_l2(
		&self,
		state: &[f64],
		field: impl Fn(Point) -> Point,
	) -> Result<f64, CfdError> {
		let c = self.coefficients(state)?;
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		let mut error = 0.;
		for (ci, cell) in self.cells.iter().enumerate() {
			for (bary, weight) in projection_quadrature(self.dimension) {
				let point = std::array::from_fn(|k| {
					cell.vertices.iter().zip(&bary).map(|(p, l)| p[k] * l).sum()
				});
				let exact = field(point);
				if exact.iter().any(|v| !v.is_finite()) {
					return Err(CfdError::InvalidInput("nonfinite analytic velocity"));
				}
				for k in 0..self.dimension {
					let value = (0..nodes)
						.map(|node| c[ci * local + k * nodes + node] * bary[node])
						.sum::<f64>();
					error += cell.volume * weight * (value - exact[k]).powi(2);
				}
			}
		}
		if !error.is_finite() {
			return Err(CfdError::InvalidInput("velocity error overflow"));
		}
		Ok(error.sqrt())
	}

	/// Integrated enstrophy 0.5 times the squared vorticity norm.
	///
	/// # Errors
	/// Rejects malformed states or overflow.
	pub fn enstrophy(&self, state: &[f64]) -> Result<f64, CfdError> {
		let c = self.coefficients(state)?;
		let nodes = self.dimension + 1;
		let local = self.dimension * nodes;
		let mut result = 0.;
		for (ci, cell) in self.cells.iter().enumerate() {
			let grad: [[f64; 3]; 3] = std::array::from_fn(|k| {
				std::array::from_fn(|j| {
					if k < self.dimension {
						(0..nodes)
							.map(|node| c[ci * local + k * nodes + node] * cell.gradients[node][j])
							.sum()
					} else {
						0.
					}
				})
			});
			let curl = [
				grad[2][1] - grad[1][2],
				grad[0][2] - grad[2][0],
				grad[1][0] - grad[0][1],
			];
			result += 0.5 * cell.volume * dot(&curl, &curl);
		}
		if !result.is_finite() {
			return Err(CfdError::InvalidInput("enstrophy overflow"));
		}
		Ok(result)
	}

	/// Reconstruct mean-zero P0 pressure and hybrid forces from every momentum equation.
	///
	/// # Errors
	/// Rejects malformed states or a singular pressure recovery system.
	pub fn reconstruct_pressure(&self, state: &[f64]) -> Result<SimplexPressureRecovery, CfdError> {
		self.reconstruct_pressure_with_boundary_scale(state, 1., 0.)
	}

	/// Reconstruct pressure from full momentum including the physical lifting acceleration.
	/// # Errors
	/// Rejects malformed state/boundary data or singular recovery.
	pub fn reconstruct_pressure_with_boundary_scale(
		&self,
		state: &[f64],
		scale: f64,
		rate: f64,
	) -> Result<SimplexPressureRecovery, CfdError> {
		let c = self.coefficients_with_boundary_scale(state, scale)?;
		let a = self.coefficients_with_boundary_scale(
			&self.drift_with_boundary_scale(state, scale, rate)?,
			rate,
		)?;
		let force = self.force(&c, scale);
		let ma = mass_apply(&self.cells, self.dimension, &a);
		let residual: Vec<_> = force.iter().zip(&ma).map(|(f, m)| f - m).collect();
		let mut rows = constraints(&self.cells, &self.faces, self.dimension);
		let normal_count = rows.len() - self.cells.len();
		let closed = !self.faces.iter().any(|f| f.outflow);
		if closed {
			let last = rows
				.pop()
				.ok_or(CfdError::Assembly("empty pressure constraints"))?;
			let last_volume = self
				.cells
				.last()
				.ok_or(CfdError::Assembly("empty mesh"))?
				.volume;
			for (row, cell) in rows.iter_mut().skip(normal_count).zip(&self.cells) {
				let gauge_weight = cell.volume / last_volume;
				for (v, l) in row.iter_mut().zip(&last) {
					*v -= gauge_weight * l;
				}
			}
		}
		if rows.len() != self.diagnostics.constraint_rank {
			return Err(CfdError::Assembly("pressure chart rank mismatch"));
		}
		let gram = rows
			.iter()
			.map(|a| rows.iter().map(|b| dot(a, b)).collect())
			.collect();
		let rhs = rows.iter().map(|r| dot(r, &residual)).collect();
		let multipliers = crate::geometry::bdm::solve(gram, rhs)?;
		let momentum_residual = residual
			.iter()
			.enumerate()
			.map(|(i, r)| {
				(r - rows
					.iter()
					.zip(&multipliers)
					.map(|(row, l)| row[i] * l)
					.sum::<f64>())
				.abs()
			})
			.fold(0., f64::max);
		let mut cell_pressure: Vec<_> = multipliers.iter().skip(normal_count).map(|p| -p).collect();
		if closed {
			let last_volume = self
				.cells
				.last()
				.ok_or(CfdError::Assembly("empty mesh"))?
				.volume;
			let weighted_sum = cell_pressure
				.iter()
				.zip(&self.cells)
				.map(|(p, c)| p * c.volume)
				.sum::<f64>();
			cell_pressure.push(-weighted_sum / last_volume);
		}
		let volume = self.cells.iter().map(|c| c.volume).sum::<f64>();
		let pressure_mean_residual = (cell_pressure
			.iter()
			.zip(&self.cells)
			.map(|(p, c)| p * c.volume)
			.sum::<f64>()
			/ volume)
			.abs();
		Ok(SimplexPressureRecovery {
			cell_pressure,
			gauge: if closed {
				"volume-weighted zero mean".into()
			} else {
				"natural outflow traction fixes pressure level".into()
			},
			normal_multipliers: multipliers[..normal_count].to_vec(),
			momentum_residual,
			continuity_residual: self.divergence_residual(state)?,
			pressure_mean_residual: if closed { pressure_mean_residual } else { 0. },
		})
	}
}
