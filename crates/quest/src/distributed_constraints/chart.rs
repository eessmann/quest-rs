//! Distributed CPQR factorization and collective constraint chart queries.
use super::planning::{ChartStep, capacity, finite, numerical, owner, partition, zeros};
use super::types::{
	ChartVector, ConstraintLift, ConstraintLimits, ConstraintResources, MultiplierGauge,
	MultiplierSolution, RankAmbiguity, RankEvidence, RankPolicy,
};
use super::wire::{reduce, scalar};
use crate::{
	Error, Result,
	collective::{CollectiveEnvironment, ExecutionContext, MpiCollectiveLane, Operation, Sequence},
	environment::Reservation,
	values::reserve_vec,
};
use quest_numerics::constraint_chart::CellWhitening;
use std::ops::Range;

/// Immutable factors, distributed R rows and local Householder slices, tied to one environment.
pub struct ConstraintChart<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	id: Sequence,
	rank: usize,
	parts: usize,
	total_cells: usize,
	dimension: usize,
	rows: usize,
	columns: usize,
	row_range: Range<usize>,
	numerical_rank: usize,
	minimum_accepted_norm: Option<f64>,
	maximum_discarded_norm: f64,
	pivots: Vec<usize>,
	whitening: Vec<CellWhitening>,
	matrix: Vec<f64>,
	reflectors: Vec<f64>,
	resources: ConstraintResources,
	limits: ConstraintLimits,
	policy: RankPolicy,
	_reservation: Reservation<'env>,
}
impl<'env, 'comm, 'runtime> ConstraintChart<'env, 'comm, 'runtime> {
	#[expect(
		clippy::too_many_arguments,
		reason = "Chart construction takes all admitted local slices and reservation together"
	)]
	pub(super) const fn new(
		environment: &'env CollectiveEnvironment<'comm, 'runtime>,
		id: Sequence,
		rank: usize,
		parts: usize,
		total_cells: usize,
		dimension: usize,
		rows: usize,
		columns: usize,
		row_range: Range<usize>,
		pivots: Vec<usize>,
		whitening: Vec<CellWhitening>,
		matrix: Vec<f64>,
		reflectors: Vec<f64>,
		resources: ConstraintResources,
		limits: ConstraintLimits,
		policy: RankPolicy,
		reservation: Reservation<'env>,
	) -> Self {
		Self {
			environment,
			id,
			rank,
			parts,
			total_cells,
			dimension,
			rows,
			columns,
			row_range,
			numerical_rank: 0,
			minimum_accepted_norm: None,
			maximum_discarded_norm: 0.,
			pivots,
			whitening,
			matrix,
			reflectors,
			resources,
			limits,
			policy,
			_reservation: reservation,
		}
	}
	#[must_use]
	pub const fn numerical_rank(&self) -> usize {
		self.numerical_rank
	}
	#[must_use]
	pub const fn nullity(&self) -> usize {
		self.rows - self.numerical_rank
	}
	#[must_use]
	pub const fn numerical_evidence(&self) -> RankEvidence {
		RankEvidence {
			numerical_rank: self.numerical_rank,
			minimum_accepted_norm: self.minimum_accepted_norm,
			maximum_discarded_norm: self.maximum_discarded_norm,
			policy: self.policy,
		}
	}
	#[must_use]
	pub fn pivots(&self) -> &[usize] {
		&self.pivots
	}
	#[must_use]
	pub const fn resources(&self) -> ConstraintResources {
		self.resources
	}
	#[must_use]
	pub fn local_row_range(&self) -> Range<usize> {
		self.row_range.clone()
	}
	#[must_use]
	pub fn local_constraint_range(&self) -> Range<usize> {
		partition(self.columns, self.rank, self.parts)
	}
	#[must_use]
	pub fn local_null_range(&self) -> Range<usize> {
		self.row_range.start.max(self.numerical_rank) - self.numerical_rank
			..self.row_range.end.max(self.numerical_rank) - self.numerical_rank
	}
	const fn row_owner(&self, index: usize) -> usize {
		owner(self.total_cells, index / self.dimension, self.parts)
	}
	fn get_row(
		&self,
		lane: &mut MpiCollectiveLane<'_>,
		values: &[f64],
		global: usize,
	) -> Result<f64> {
		let value = if self.row_range.contains(&global) {
			values[global - self.row_range.start]
		} else {
			0.
		};
		scalar(lane, self.rank, self.parts, self.row_owner(global), value)
	}
	fn get_r(&self, lane: &mut MpiCollectiveLane<'_>, row: usize, col: usize) -> Result<f64> {
		let value = if self.row_range.contains(&row) {
			self.matrix[(row - self.row_range.start) * self.columns + col]
		} else {
			0.
		};
		scalar(lane, self.rank, self.parts, self.row_owner(row), value)
	}
	fn get_column(
		&self,
		lane: &mut MpiCollectiveLane<'_>,
		values: &[f64],
		col: usize,
	) -> Result<f64> {
		let range = self.local_constraint_range();
		let value = if range.contains(&col) {
			values[col - range.start]
		} else {
			0.
		};
		scalar(
			lane,
			self.rank,
			self.parts,
			owner(self.columns, col, self.parts),
			value,
		)
	}
	/// A distributed sum or norm: an exchange, then an agreement on its finiteness.
	fn sum(&self, step: &mut ChartStep<'_, '_, '_>, value: f64, norm: bool) -> Result<f64> {
		let value = step.exchange(|lane| reduce(lane, self.rank, self.parts, value, norm))?;
		step.agree(if value.is_finite() {
			Ok(value)
		} else {
			Err(Error::Value("nonfinite distributed chart reduction"))
		})
	}
	#[allow(
		clippy::too_many_lines,
		clippy::float_cmp,
		reason = "Explicit distributed phases and exact residual-norm ties use original column IDs"
	)]
	pub(super) fn factor(
		&mut self,
		step: &mut ChartStep<'_, '_, '_>,
	) -> Result<Option<RankAmbiguity>> {
		let local = self.row_range.len();
		let t = self.rows.min(self.columns);
		for k in 0..t {
			let mut best = k;
			let mut best_norm = -1.;
			for j in k..self.columns {
				let mut norm = 0_f64;
				for i in 0..local {
					if self.row_range.start + i >= k {
						norm = norm.hypot(self.matrix[i * self.columns + j]);
					}
				}
				let norm = self.sum(step, norm, true)?;
				if norm > best_norm || (norm == best_norm && self.pivots[j] < self.pivots[best]) {
					best = j;
					best_norm = norm;
				}
			}
			if best_norm <= self.policy.zero_at_most {
				self.maximum_discarded_norm = best_norm;
				break;
			}
			if best_norm < self.policy.nonzero_at_least {
				return Ok(Some(RankAmbiguity {
					candidate_rank: k,
					original_column: self.pivots[best],
					observed_norm: best_norm,
					zero_at_most: self.policy.zero_at_most,
					nonzero_at_least: self.policy.nonzero_at_least,
				}));
			}
			for i in 0..local {
				self.matrix
					.swap(i * self.columns + k, i * self.columns + best);
			}
			self.pivots.swap(k, best);
			let head = if self.row_range.contains(&k) {
				self.matrix[(k - self.row_range.start) * self.columns + k]
			} else {
				0.
			};
			let head =
				step.exchange(|lane| scalar(lane, self.rank, self.parts, self.row_owner(k), head))?;
			let sign = if head >= 0. { 1. } else { -1. };
			let denom = (2. * (1. + (head / best_norm).abs())).sqrt();
			for i in 0..local {
				let global = self.row_range.start + i;
				self.reflectors[k * local + i] = if global >= k {
					(self.matrix[i * self.columns + k] / best_norm
						+ if global == k { sign } else { 0. })
						/ denom
				} else {
					0.
				};
			}
			for j in k..self.columns {
				let mut dot = 0.;
				for i in 0..local {
					dot = self.reflectors[k * local + i]
						.mul_add(self.matrix[i * self.columns + j], dot);
				}
				let dot = self.sum(step, dot, false)?;
				let mut column_finite = true;
				for i in 0..local {
					let value = (-2. * self.reflectors[k * local + i])
						.mul_add(dot, self.matrix[i * self.columns + j]);
					self.matrix[i * self.columns + j] = value;
					column_finite &= value.is_finite();
				}
				if !column_finite {
					return Err(Error::Value("nonfinite QR column update"));
				}
			}
			for i in 0..local {
				let global = self.row_range.start + i;
				if global == k {
					self.matrix[i * self.columns + k] = -sign * best_norm;
				} else if global > k {
					self.matrix[i * self.columns + k] = 0.;
				}
			}
			self.numerical_rank = k + 1;
			self.minimum_accepted_norm = Some(
				self.minimum_accepted_norm
					.map_or(best_norm, |old| old.min(best_norm)),
			);
		}
		Ok(None)
	}
	fn admit_query(
		&self,
		step: &mut ChartStep<'_, '_, '_>,
		input: &[f64],
		expected: usize,
	) -> Result<Reservation<'env>> {
		if input.len() != expected {
			return Err(Error::Value("constraint query local shape"));
		}
		finite(input)?;
		capacity(
			step,
			&self.environment.resources,
			self.resources.query_peak_bytes,
			self.limits,
			self.environment.node_placement(),
		)?;
		self.environment
			.resources
			.reserve(self.resources.query_peak_bytes)
	}
	fn apply_q(
		&self,
		step: &mut ChartStep<'_, '_, '_>,
		v: &mut [f64],
		transpose: bool,
	) -> Result<()> {
		let local = self.row_range.len();
		for index in 0..self.numerical_rank {
			let k = if transpose {
				index
			} else {
				self.numerical_rank - 1 - index
			};
			let mut dot = 0.;
			for (i, &x) in v.iter().enumerate() {
				dot = self.reflectors[k * local + i].mul_add(x, dot);
			}
			let dot = self.sum(step, dot, false)?;
			for (i, x) in v.iter_mut().enumerate() {
				*x = (-2. * self.reflectors[k * local + i]).mul_add(dot, *x);
			}
			finite(v)?;
		}
		Ok(())
	}
	fn whiten(&self, v: &mut [f64], operation: u8) -> Result<()> {
		for (cell, w) in v.chunks_exact_mut(self.dimension).zip(&self.whitening) {
			numerical(match operation {
				0 => w.velocity_to_coordinates(cell),
				1 => w.coordinates_to_velocity(cell),
				2 => w.force_to_coordinates(cell),
				_ => w.coordinates_to_force(cell),
			})?;
		}
		Ok(())
	}
	/// One chart query: a collective step that touches this chart.
	fn query<U>(
		&self,
		operation: Operation,
		body: impl FnOnce(&mut ChartStep<'_, '_, '_>) -> Result<U>,
	) -> Result<U> {
		self.environment.step(operation, &[self.id], |step| {
			let value = body(step)?;
			step.commit(value, |value, _| Ok(value))
		})
	}
	/// u=L^-T Q [0; a], retaining every null coordinate.
	/// # Errors
	/// Rejects local input shape/nonfinite values or live storage admission before publishing output.
	pub fn lift_null(&self, local_null: &[f64]) -> Result<ChartVector<'env>> {
		self.query(Operation::ChartLiftNull, |step| {
			let reservation = self.admit_query(step, local_null, self.local_null_range().len())?;
			let mut v = zeros(self.row_range.len())?;
			for (global, x) in self.row_range.clone().zip(&mut v) {
				if global >= self.numerical_rank {
					*x = local_null[global - self.row_range.start.max(self.numerical_rank)];
				}
			}
			self.apply_q(step, &mut v, false)?;
			self.whiten(&mut v, 1)?;
			Ok(ChartVector {
				values: v,
				range: self.local_row_range(),
				_reservation: reservation,
			})
		})
	}
	/// a=(Q^T L^T u)_tail.
	/// # Errors
	/// Rejects shape, arithmetic or live storage admission.
	pub fn lower_velocity(&self, local_velocity: &[f64]) -> Result<ChartVector<'env>> {
		self.query(Operation::ChartLowerVelocity, |step| {
			let reservation = self.admit_query(step, local_velocity, self.row_range.len())?;
			let mut v = reserve_vec(local_velocity.len())?;
			v.extend_from_slice(local_velocity);
			self.whiten(&mut v, 0)?;
			self.apply_q(step, &mut v, true)?;
			let offset = self
				.numerical_rank
				.saturating_sub(self.row_range.start)
				.min(v.len());
			v.drain(..offset);
			Ok(ChartVector {
				values: v,
				range: self.local_null_range(),
				_reservation: reservation,
			})
		})
	}
	/// Reduced dual force (Q^T L^-1 f)_tail.
	/// # Errors
	/// Rejects input, arithmetic or resource admission.
	pub fn project_force_to_null(&self, local_force: &[f64]) -> Result<ChartVector<'env>> {
		self.query(Operation::ChartProjectForceToNull, |step| {
			let reservation = self.admit_query(step, local_force, self.row_range.len())?;
			let mut v = reserve_vec(local_force.len())?;
			v.extend_from_slice(local_force);
			self.whiten(&mut v, 2)?;
			self.apply_q(step, &mut v, true)?;
			let offset = self
				.numerical_rank
				.saturating_sub(self.row_range.start)
				.min(v.len());
			v.drain(..offset);
			Ok(ChartVector {
				values: v,
				range: self.local_null_range(),
				_reservation: reservation,
			})
		})
	}
	/// Values for all original constraint IDs from the numerical factorization,
	/// sharded by original column ID.
	/// # Errors
	/// Rejects shape, arithmetic and capacity before publishing local output.
	pub fn constraint_values(&self, local_velocity: &[f64]) -> Result<ChartVector<'env>> {
		self.query(Operation::ChartConstraintValues, |step| {
			let reservation = self.admit_query(step, local_velocity, self.row_range.len())?;
			let mut v = reserve_vec(local_velocity.len())?;
			v.extend_from_slice(local_velocity);
			let mut g = zeros(self.local_constraint_range().len())?;
			self.whiten(&mut v, 0)?;
			self.apply_q(step, &mut v, true)?;
			let range = self.local_constraint_range();
			for (j, &original) in self.pivots.iter().enumerate() {
				let value = step.exchange(|lane| {
					let mut value = 0.;
					for k in 0..self.numerical_rank {
						let r = self.get_r(lane, k, j)?;
						let b = self.get_row(lane, &v, k)?;
						value = r.mul_add(b, value);
					}
					Ok::<_, Error>(value)
				})?;
				finite(&[value])?;
				if range.contains(&original) {
					g[original - range.start] = value;
				}
			}
			Ok(ChartVector {
				values: g,
				range,
				_reservation: reservation,
			})
		})
	}
	/// Solve all constraints, verifying dependent rows before returning a minimum mass norm lift.
	/// # Errors
	/// Rejects incompatible RHS, nonfinite arithmetic, input shape or capacity.
	pub fn lift_constraints(&self, local_rhs: &[f64]) -> Result<ConstraintLift<'env>> {
		self.query(Operation::ChartLiftConstraints, |step| {
			let reservation =
				self.admit_query(step, local_rhs, self.local_constraint_range().len())?;
			let mut b = zeros(self.row_range.len())?;
			for k in 0..self.numerical_rank {
				let value = step.exchange(|lane| {
					let mut value = self.get_column(lane, local_rhs, self.pivots[k])?;
					for j in 0..k {
						let r = self.get_r(lane, j, k)?;
						value = (-r).mul_add(self.get_row(lane, &b, j)?, value);
					}
					Ok::<_, Error>(value / self.get_r(lane, k, k)?)
				})?;
				finite(&[value])?;
				if self.row_range.contains(&k) {
					b[k - self.row_range.start] = value;
				}
			}
			let (residual, rhs_norm) = step.exchange(|lane| {
				let mut residual = 0_f64;
				let mut rhs_norm = 0_f64;
				for (j, &original) in self.pivots.iter().enumerate() {
					let mut predicted = 0.;
					for k in 0..self.numerical_rank {
						predicted = self
							.get_r(lane, k, j)?
							.mul_add(self.get_row(lane, &b, k)?, predicted);
					}
					let rhs = self.get_column(lane, local_rhs, original)?;
					residual = residual.hypot(predicted - rhs);
					rhs_norm = rhs_norm.hypot(rhs);
				}
				Ok::<_, Error>((residual, rhs_norm))
			})?;
			if !(residual.is_finite()
				&& rhs_norm.is_finite()
				&& residual / rhs_norm.max(1.) <= self.policy.compatibility_tolerance)
			{
				return Err(Error::Value("incompatible constraint RHS"));
			}
			self.apply_q(step, &mut b, false)?;
			self.whiten(&mut b, 1)?;
			Ok(ConstraintLift {
				velocity: ChartVector {
					values: b,
					range: self.local_row_range(),
					_reservation: reservation,
				},
				compatibility_residual: residual,
			})
		})
	}
	/// Generic multiplier solve with dependent pivot multipliers fixed to zero.
	/// This is an algebraic gauge, not a physical pressure normalization/certificate.
	/// # Errors
	/// Rejects shape/nonfinite arithmetic or live resource admission.
	pub fn multipliers_from_force(&self, local_force: &[f64]) -> Result<MultiplierSolution<'env>> {
		self.query(Operation::ChartMultipliersFromForce, |step| {
			let reservation = self.admit_query(step, local_force, self.row_range.len())?;
			let mut h = reserve_vec(local_force.len())?;
			h.extend_from_slice(local_force);
			let mut lambda = zeros(self.local_constraint_range().len())?;
			self.whiten(&mut h, 2)?;
			self.apply_q(step, &mut h, true)?;
			let range = self.local_constraint_range();
			for k in (0..self.numerical_rank).rev() {
				let value = step.exchange(|lane| {
					let mut value = self.get_row(lane, &h, k)?;
					for j in k + 1..self.numerical_rank {
						value = (-self.get_r(lane, k, j)?)
							.mul_add(self.get_column(lane, &lambda, self.pivots[j])?, value);
					}
					Ok::<_, Error>(value / self.get_r(lane, k, k)?)
				})?;
				finite(&[value])?;
				let original = self.pivots[k];
				if range.contains(&original) {
					lambda[original - range.start] = value;
				}
			}
			Ok(MultiplierSolution {
				values: ChartVector {
					values: lambda,
					range,
					_reservation: reservation,
				},
				gauge: MultiplierGauge::PivotedDependentZero,
			})
		})
	}
	/// C^T lambda using retained R and all original multiplier rows.
	/// # Errors
	/// Rejects local shape, arithmetic or capacity.
	pub fn multiplier_force(&self, local_lambda: &[f64]) -> Result<ChartVector<'env>> {
		self.query(Operation::ChartMultiplierForce, |step| {
			let reservation =
				self.admit_query(step, local_lambda, self.local_constraint_range().len())?;
			let mut v = zeros(self.row_range.len())?;
			for k in 0..self.numerical_rank {
				let value = step.exchange(|lane| {
					let mut value = 0.;
					for (j, &original) in self.pivots.iter().enumerate() {
						value = self
							.get_r(lane, k, j)?
							.mul_add(self.get_column(lane, local_lambda, original)?, value);
					}
					Ok::<_, Error>(value)
				})?;
				finite(&[value])?;
				if self.row_range.contains(&k) {
					v[k - self.row_range.start] = value;
				}
			}
			self.apply_q(step, &mut v, false)?;
			self.whiten(&mut v, 3)?;
			Ok(ChartVector {
				values: v,
				range: self.local_row_range(),
				_reservation: reservation,
			})
		})
	}
}
