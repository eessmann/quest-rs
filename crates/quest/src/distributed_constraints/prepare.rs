//! Collective admission, whitening and CPQR preparation of distributed constraint charts.
use super::chart::ConstraintChart;
use super::planning::{add, capacity, metadata, mul, numerical, partition, plan, zeros};
use super::types::{ChartOutcome, ConstraintLimits, ConstraintShard, RankPolicy};
use crate::{
	Error, Result,
	collective::{CollectiveEnvironment, ExecutionContext, Operation},
	values::reserve_vec,
};
use quest_numerics::constraint_chart::{CellInput, CellWhitening};

impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Generate only this rank's complete cells, under collective admission before allocation.
	/// Callbacks are scalar and must not perform mismatched MPI collectives.
	/// Admission charges their invocation counts; callback-internal work and
	/// allocations are caller-owned.
	/// # Errors
	/// Agrees dimensions, capacities and any local allocation/generator failure.
	#[allow(
		clippy::too_many_arguments,
		reason = "Explicit source dimensions, rank policy and two independent scalar block generators"
	)]
	pub fn prepare_constraint_chart_from_fn(
		&self,
		total_cells: usize,
		dimension: usize,
		constraint_count: usize,
		limits: ConstraintLimits,
		policy: RankPolicy,
		mut mass_value: impl FnMut(usize, usize, usize) -> Result<f64>,
		mut constraint_value: impl FnMut(usize, usize, usize) -> Result<f64>,
	) -> Result<ChartOutcome<'_, 'comm, 'runtime>> {
		let placement = self.node_placement();
		let shard = self.step(Operation::GenerateConstraintShard, &[], |step| {
			let rank = step.rank();
			let parts = step.ranks();
			metadata(
				step,
				total_cells,
				dimension,
				constraint_count,
				limits,
				policy,
			)?;
			let local_cells = partition(total_cells, rank, parts).len();
			let input_bytes = add(
				mul(
					mul(
						local_cells,
						add(
							mul(dimension, dimension)?,
							mul(dimension, constraint_count)?,
						)?,
					)?,
					8,
				)?,
				mul(local_cells, size_of::<CellInput>())?,
			)?;
			let resources = plan(
				total_cells,
				dimension,
				constraint_count,
				rank,
				parts,
				input_bytes,
				limits,
				policy,
			)?;
			capacity(
				step,
				&self.resources,
				resources.construction_peak_bytes,
				limits,
				placement,
			)?;
			let input_reservation = self.resources.reserve(input_bytes)?;
			let range = partition(total_cells, rank, parts);
			let mut cells = reserve_vec(range.len())?;
			for cell_id in range {
				let mut mass = reserve_vec(mul(dimension, dimension)?)?;
				let mut ct = reserve_vec(mul(dimension, constraint_count)?)?;
				for i in 0..dimension {
					for j in 0..dimension {
						mass.push(mass_value(cell_id, i, j)?);
					}
					for j in 0..constraint_count {
						ct.push(constraint_value(cell_id, i, j)?);
					}
				}
				cells.push(CellInput {
					cell_id,
					dimension,
					mass,
					constraints_transpose: ct,
				});
			}
			let shard = ConstraintShard::from_parts(
				total_cells,
				mul(total_cells, dimension)?,
				constraint_count,
				rank,
				parts,
				cells,
			)?;
			step.commit(shard, |shard, _| {
				drop(input_reservation);
				Ok::<_, Error>(shard)
			})
		})?;
		self.prepare_constraint_chart(shard, limits, policy)
	}
	/// Import already-local blocks; source creation failures must be agreed by the caller.
	/// # Errors
	/// Agrees ownership, actual capacities, mass and arithmetic admission. Transport failure is fatal.
	#[allow(
		clippy::too_many_lines,
		reason = "Collective phase agreements stay beside their allocations and numerical preflights"
	)]
	pub fn prepare_constraint_chart(
		&self,
		shard: ConstraintShard,
		limits: ConstraintLimits,
		policy: RankPolicy,
	) -> Result<ChartOutcome<'_, 'comm, 'runtime>> {
		let placement = self.node_placement();
		self.step(Operation::PrepareConstraintChart, &[], |step| {
			let rank = step.rank();
			let parts = step.ranks();
			if shard.rank != rank || shard.parts != parts {
				return Err(Error::Value("constraint communicator ownership"));
			}
			metadata(
				step,
				shard.total_cells,
				shard.dimension,
				shard.columns,
				limits,
				policy,
			)?;
			let mut input_bytes = mul(shard.cells.capacity(), size_of::<CellInput>())?;
			for cell in &shard.cells {
				input_bytes = add(
					input_bytes,
					mul(
						add(cell.mass.capacity(), cell.constraints_transpose.capacity())?,
						8,
					)?,
				)?;
			}
			let resources = plan(
				shard.total_cells,
				shard.dimension,
				shard.columns,
				rank,
				parts,
				input_bytes,
				limits,
				policy,
			)?;
			capacity(
				step,
				&self.resources,
				resources.construction_peak_bytes,
				limits,
				placement,
			)?;
			let reservation = self.resources.reserve(resources.retained_bytes)?;
			let temporary = self
				.resources
				.reserve(resources.construction_peak_bytes - resources.retained_bytes)?;
			let rows = mul(shard.total_cells, shard.dimension)?;
			let cell_range = partition(shard.total_cells, rank, parts);
			let row_range =
				mul(cell_range.start, shard.dimension)?..mul(cell_range.end, shard.dimension)?;
			let mut whitening = reserve_vec(shard.cells.len())?;
			let mut matrix = zeros(resources.local_matrix_entries)?;
			let reflectors = zeros(resources.local_reflector_entries)?;
			let mut pivots = reserve_vec(shard.columns)?;
			pivots.extend(0..shard.columns);
			let mut scratch = zeros(shard.dimension)?;
			let (total_cells, dimension, columns) =
				(shard.total_cells, shard.dimension, shard.columns);
			for (local_cell, cell) in shard.cells.into_iter().enumerate() {
				let mut mass = reserve_vec(cell.mass.len())?;
				mass.extend_from_slice(&cell.mass);
				let w = numerical(CellWhitening::new(
					cell.dimension,
					mass,
					limits.max_local_bytes,
				))?;
				for j in 0..columns {
					for i in 0..dimension {
						scratch[i] = cell.constraints_transpose[i * columns + j];
					}
					numerical(w.force_to_coordinates(&mut scratch))?;
					for i in 0..dimension {
						matrix[(local_cell * dimension + i) * columns + j] = scratch[i];
					}
				}
				whitening.push(w);
			}
			let mut chart = ConstraintChart::new(
				self,
				step.sequence(),
				rank,
				parts,
				total_cells,
				dimension,
				rows,
				columns,
				row_range,
				pivots,
				whitening,
				matrix,
				reflectors,
				resources,
				limits,
				policy,
				reservation,
			);
			let outcome = chart.factor(step)?;
			step.commit((chart, outcome), |(chart, outcome), _| {
				drop(temporary);
				Ok(outcome.map_or_else(|| ChartOutcome::Prepared(chart), ChartOutcome::Ambiguous))
			})
		})
	}
}
