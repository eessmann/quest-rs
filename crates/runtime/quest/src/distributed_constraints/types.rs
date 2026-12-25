//! Public value, shard, evidence and output types for distributed constraint charts.
use super::chart::ConstraintChart;
use super::planning::partition;
use crate::{Error, Result, environment::Reservation};
use quest_numerics::constraint_chart::CellInput;
use std::ops::Range;

/// Explicit binary64 pivot-norm decision band, in whitened absolute units.
#[derive(Clone, Copy, Debug)]
pub struct RankPolicy {
	pub zero_at_most: f64,
	pub nonzero_at_least: f64,
	pub compatibility_tolerance: f64,
}
impl Default for RankPolicy {
	fn default() -> Self {
		Self {
			zero_at_most: 1e-12,
			nonzero_at_least: 1e-10,
			compatibility_tolerance: 1e-10,
		}
	}
}
/// Logical resource bounds, excluding MPI implementation-internal allocations.
#[derive(Clone, Copy, Debug)]
pub struct ConstraintLimits {
	pub max_rows: usize,
	pub max_constraints: usize,
	pub max_construct_work: usize,
	pub max_query_work: usize,
	pub max_transport_bytes: usize,
	pub max_local_bytes: usize,
}
impl Default for ConstraintLimits {
	fn default() -> Self {
		Self {
			max_rows: 1_048_576,
			max_constraints: 1_048_576,
			max_construct_work: 268_435_456,
			max_query_work: 268_435_456,
			max_transport_bytes: usize::MAX,
			max_local_bytes: 268_435_456,
		}
	}
}
/// Storage capacities and conservative work/global directed payload ceilings.
#[derive(Clone, Copy, Debug)]
pub struct ConstraintResources {
	pub local_rows: usize,
	pub local_matrix_entries: usize,
	pub local_reflector_entries: usize,
	pub retained_bytes: usize,
	pub construction_peak_bytes: usize,
	pub query_peak_bytes: usize,
	pub construct_work: usize,
	pub query_work: usize,
	pub construction_transport_bytes: usize,
	pub query_transport_bytes: usize,
	pub max_packet_bytes: usize,
}
/// Disjoint complete uniform cell ranges. Mixed dimensions are explicitly rejected.
pub struct ConstraintShard {
	pub(super) total_cells: usize,
	pub(super) dimension: usize,
	pub(super) columns: usize,
	pub(super) rank: usize,
	pub(super) parts: usize,
	pub(super) cells: Vec<CellInput>,
}
impl ConstraintShard {
	/// # Errors
	/// Rejects incomplete/duplicate ownership, mixed cell dimensions, shape or nonfinite blocks.
	pub fn from_parts(
		total_cells: usize,
		total_rows: usize,
		constraint_count: usize,
		rank: usize,
		parts: usize,
		cells: Vec<CellInput>,
	) -> Result<Self> {
		if total_cells == 0
			|| total_rows == 0
			|| !total_rows.is_multiple_of(total_cells)
			|| !parts.is_power_of_two()
			|| rank >= parts
		{
			return Err(Error::Value("constraint shard dimensions/ownership"));
		}
		let dimension = total_rows / total_cells;
		let range = partition(total_cells, rank, parts);
		if range.len() != cells.len() {
			return Err(Error::Value("constraint shard cell coverage"));
		}
		for (cell, id) in cells.iter().zip(range) {
			if cell.cell_id != id
				|| cell.dimension != dimension
				|| dimension.checked_mul(dimension) != Some(cell.mass.len())
				|| dimension.checked_mul(constraint_count) != Some(cell.constraints_transpose.len())
				|| cell
					.mass
					.iter()
					.chain(&cell.constraints_transpose)
					.any(|x| !x.is_finite())
			{
				return Err(Error::Value("constraint shard cell block"));
			}
		}
		Ok(Self {
			total_cells,
			dimension,
			columns: constraint_count,
			rank,
			parts,
			cells,
		})
	}
}
/// Numerical pivot evidence under an explicit absolute band; not an exact rank proof.
#[derive(Clone, Copy, Debug)]
pub struct RankEvidence {
	pub numerical_rank: usize,
	pub minimum_accepted_norm: Option<f64>,
	pub maximum_discarded_norm: f64,
	pub policy: RankPolicy,
}
/// Ambiguous numerical pivot; no reusable operator is published.
#[derive(Clone, Debug)]
pub struct RankAmbiguity {
	pub candidate_rank: usize,
	pub original_column: usize,
	pub observed_norm: f64,
	pub zero_at_most: f64,
	pub nonzero_at_least: f64,
}
#[allow(
	clippy::large_enum_variant,
	reason = "Fallibly admitted chart owner returns without an extra infallible allocation"
)]
pub enum ChartOutcome<'env, 'comm, 'runtime> {
	Prepared(ConstraintChart<'env, 'comm, 'runtime>),
	Ambiguous(RankAmbiguity),
}
/// Local output storage stays charged to the originating environment until drop.
/// Conservatively retains the complete admitted query scratch allowance, even
/// after transient query buffers have been freed.
pub struct ChartVector<'env> {
	pub(super) values: Vec<f64>,
	pub(super) range: Range<usize>,
	pub(super) _reservation: Reservation<'env>,
}
impl ChartVector<'_> {
	#[must_use]
	pub fn as_slice(&self) -> &[f64] {
		&self.values
	}
	#[must_use]
	pub fn global_range(&self) -> Range<usize> {
		self.range.clone()
	}
}
/// Generic algebraic gauge; CFD pressure normalization is a separate operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiplierGauge {
	PivotedDependentZero,
}
pub struct MultiplierSolution<'env> {
	pub values: ChartVector<'env>,
	pub gauge: MultiplierGauge,
}
pub struct ConstraintLift<'env> {
	pub velocity: ChartVector<'env>,
	pub compatibility_residual: f64,
}
