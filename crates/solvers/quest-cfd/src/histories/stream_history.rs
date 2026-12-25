//! Locally generated causal history rows, with no complete matrix or RHS allocation.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "Checked global dimensions and the admitted layout bound indexed arithmetic"
)]
use crate::{
	CfdError,
	histories::temporal_layout::{TemporalGrid, TemporalLayout},
};
use quest_numerics::{Complex64, sparse_stream::SparseEntry};
use std::ops::Range;

/// Immutable row-addressable lifted dynamics. Source queries never require a
/// complete lifted vector.
///
/// Implementations admit their own kernels before use.
/// Declarations must be stable, and include all borrowed kernel storage and
/// transient row/source work; classical lookup is not a coherent oracle.
pub trait HistoryRowDynamics {
	fn dimension(&self) -> usize;
	fn max_row_entries(&self) -> usize;
	/// # Errors
	/// Rejects storage-accounting overflow.
	fn retained_bytes(&self) -> Result<usize, CfdError>;
	fn row_query_bytes(&self) -> usize;
	/// Upper bound for either one row visit or one scalar source query.
	fn row_query_work(&self) -> usize;
	/// Emit deterministic row entries, including duplicates in canonical source order.
	/// # Errors
	/// Reports recipe or visitor failures.
	fn visit_row(
		&self,
		time: f64,
		row: usize,
		visitor: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError>;
	/// # Errors
	/// Reports source domain or indexing failures.
	fn source_entry(&self, time: f64, row: usize) -> Result<Complex64, CfdError>;
}
#[derive(Clone, Copy, Debug)]
pub struct HistoryStreamLimits {
	pub max_dimension: usize,
	pub max_bytes: usize,
	pub max_work_per_visit: usize,
}
impl Default for HistoryStreamLimits {
	fn default() -> Self {
		Self {
			max_dimension: usize::MAX,
			max_bytes: 268_435_456,
			max_work_per_visit: 100_000_000,
		}
	}
}
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct HistoryStreamResources {
	pub dimension: usize,
	pub maximum_row_entries: usize,
	/// Kernel, fixed recipe, one local row buffer and declared query scratch.
	pub peak_managed_bytes: usize,
	pub maximum_work_per_row: usize,
	/// Includes gaps reserved for absent entries; independent of partitioning.
	pub ordinal_slots: u64,
}
/// Borrowed immutable recipe for the exact same temporal DG as `HistorySystem`.
///
/// Storage does not grow with the time horizon's number of coefficients. A
/// single row iterator is admitted at a time by its caller's aggregate budget;
/// simultaneous independent iterators each own and charge a row buffer.
///
/// Without a named `D` it streams any dynamics, which is how a lift hands out its history.
pub struct TemporalHistoryRecipe<'a, D: HistoryRowDynamics + ?Sized = dyn HistoryRowDynamics + 'a> {
	dynamics: &'a D,
	layout: TemporalLayout,
	max_generator_entries: usize,
	limits: HistoryStreamLimits,
	resources: HistoryStreamResources,
}
impl<'a, D: HistoryRowDynamics + ?Sized> TemporalHistoryRecipe<'a, D> {
	/// Admit index space and one row's simultaneous resources before any allocation.
	/// # Errors
	/// Rejects dimension, count or ordinal overflow and storage budgets.
	pub fn new(
		dynamics: &'a D,
		grid: &TemporalGrid,
		limits: HistoryStreamLimits,
	) -> Result<Self, CfdError> {
		let layout = TemporalLayout::new(grid, dynamics.dimension())?;
		let dimension = layout.dimension();
		let max_generator_entries = dynamics.max_row_entries();
		let maximum_row_entries = max_generator_entries
			.checked_add(layout.nodes_per_slab())
			.and_then(|v| v.checked_add(1))
			.ok_or(CfdError::InvalidInput("streaming row overflow"))?;
		let ordinal_slots = u64::try_from(dimension)
			.ok()
			.and_then(|n| n.checked_mul(u64::try_from(maximum_row_entries).ok()?))
			.ok_or(CfdError::InvalidInput("streaming history ordinal overflow"))?;
		let peak_managed_bytes = maximum_row_entries
			.checked_mul(size_of::<SparseEntry>())
			.and_then(|v| v.checked_add(size_of::<HistoryRows<'_, '_, D>>() + size_of::<Self>()))
			.and_then(|v| v.checked_add(dynamics.row_query_bytes()))
			.and_then(|v| v.checked_add(dynamics.retained_bytes().ok()?))
			.ok_or(CfdError::InvalidInput("streaming history storage overflow"))?;
		let maximum_work_per_row = maximum_row_entries
			.checked_mul(16)
			.and_then(|v| v.checked_add(dynamics.row_query_work()))
			.ok_or(CfdError::InvalidInput("streaming history work overflow"))?;
		if dimension > limits.max_dimension || peak_managed_bytes > limits.max_bytes {
			return Err(CfdError::InvalidInput(
				"streaming history exceeds admission",
			));
		}
		Ok(Self {
			dynamics,
			layout,
			max_generator_entries,
			limits,
			resources: HistoryStreamResources {
				dimension,
				maximum_row_entries,
				peak_managed_bytes,
				maximum_work_per_row,
				ordinal_slots,
			},
		})
	}
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.resources.dimension
	}
	#[must_use]
	pub const fn layout(&self) -> TemporalLayout {
		self.layout
	}
	#[must_use]
	pub const fn resources(&self) -> HistoryStreamResources {
		self.resources
	}
	/// The layout's words and this stream's row shape: what every rank must agree on.
	/// Readouts compare layouts by value and ignore the row shape.
	#[cfg(feature = "distributed")]
	pub(crate) fn agreement_words(&self) -> Result<[u64; 11], CfdError> {
		let word = |n: usize| {
			u64::try_from(n).map_err(|_| CfdError::InvalidInput("streaming row shape width"))
		};
		let mut words = [0; 11];
		words[..8].copy_from_slice(&self.layout.words());
		words[8] = word(self.max_generator_entries)?;
		words[9] = word(self.resources.maximum_row_entries)?;
		words[10] = self.resources.ordinal_slots;
		Ok(words)
	}
	/// Produce only the caller-owned contiguous rows, preserving global input ordinals.
	/// A failed recipe terminates the iterator after returning one error. The caller
	/// must collectively agree errors before using any partially produced resource.
	/// # Errors
	/// Rejects invalid ranges, row-query work budgets and allocation failure.
	pub fn rows(&self, range: Range<usize>) -> Result<HistoryRows<'_, 'a, D>, CfdError> {
		if range.start > range.end
			|| range.end > self.dimension()
			|| range
				.len()
				.checked_mul(self.resources.maximum_work_per_row)
				.is_none_or(|v| v > self.limits.max_work_per_visit)
		{
			return Err(CfdError::InvalidInput("streaming row range/work budget"));
		}
		let mut buffer = Vec::new();
		buffer
			.try_reserve_exact(self.resources.maximum_row_entries)
			.map_err(|_| CfdError::InvalidInput("streaming row allocation"))?;
		Ok(HistoryRows {
			recipe: self,
			range,
			buffer,
			offset: 0,
			failed: false,
		})
	}
	/// Evaluate a scalar RHS coefficient from an independently prepared initial-state recipe.
	/// Initial callback costs belong to the caller. Source query storage/work is charged here.
	/// # Errors
	/// Rejects row/work admission, source errors, nonfinite initial or resulting values.
	pub fn rhs_value(
		&self,
		row: usize,
		mut initial: impl FnMut(usize) -> Result<Complex64, CfdError>,
	) -> Result<Complex64, CfdError> {
		if self.resources.maximum_work_per_row > self.limits.max_work_per_visit {
			return Err(CfdError::InvalidInput("streaming RHS work budget"));
		}
		let (node, configuration) = self.layout.locate(row)?;
		let source = self.dynamics.source_entry(node.time(), configuration)?;
		let mut value = node.quadrature_weight() * source;
		if node.slab() == 0 && node.node() == 0 {
			value += initial(configuration)?;
		}
		if !source.re.is_finite()
			|| !source.im.is_finite()
			|| !value.re.is_finite()
			|| !value.im.is_finite()
		{
			return Err(CfdError::InvalidInput("nonfinite streaming RHS"));
		}
		Ok(value)
	}
}
/// Bounded iterator storage is one row, regardless of total or local matrix size.
pub struct HistoryRows<'r, 'a, D: HistoryRowDynamics + ?Sized> {
	recipe: &'r TemporalHistoryRecipe<'a, D>,
	range: Range<usize>,
	buffer: Vec<SparseEntry>,
	offset: usize,
	failed: bool,
}
impl<D: HistoryRowDynamics + ?Sized> HistoryRows<'_, '_, D> {
	/// Actual owned row buffer capacity plus iterator metadata, without borrowed kernels.
	/// # Errors
	/// Rejects capacity accounting overflow.
	pub fn retained_bytes(&self) -> Result<usize, CfdError> {
		self.buffer
			.capacity()
			.checked_mul(size_of::<SparseEntry>())
			.and_then(|n| n.checked_add(size_of::<Self>()))
			.ok_or(CfdError::InvalidInput(
				"streaming actual row capacity overflow",
			))
	}

	fn fill(&mut self, row: usize) -> Result<(), CfdError> {
		self.buffer.clear();
		self.offset = 0;
		let recipe = self.recipe;
		let layout = recipe.layout;
		let (node, configuration) = layout.locate(row)?;
		let ordinal = u64::try_from(row)
			.ok()
			.and_then(|r| r.checked_mul(u64::try_from(recipe.resources.maximum_row_entries).ok()?))
			.ok_or(CfdError::InvalidInput("history ordinal overflow"))?;
		let stiffness = layout.order().stiffness()[node.node()];
		for (b, &k) in stiffness.iter().enumerate() {
			if k != 0. {
				self.buffer.push(SparseEntry {
					row,
					column: layout.node(node.slab(), b)?.node_block().start + configuration,
					ordinal: ordinal
						+ u64::try_from(b)
							.map_err(|_| CfdError::InvalidInput("temporal ordinal"))?,
					value: Complex64::new(k, 0.),
				});
			}
		}
		let q = layout.nodes_per_slab();
		if node.slab() > 0 && node.node() == 0 {
			let previous = layout.node(node.slab() - 1, q - 1)?;
			self.buffer.push(SparseEntry {
				row,
				column: previous.node_block().start + configuration,
				ordinal: ordinal
					+ u64::try_from(q).map_err(|_| CfdError::InvalidInput("temporal ordinal"))?,
				value: Complex64::new(-1., 0.),
			});
		}
		let mut count = 0usize;
		recipe
			.dynamics
			.visit_row(node.time(), configuration, &mut |column, value| {
				if column >= layout.configuration_dimension()
					|| count >= recipe.max_generator_entries
					|| !value.re.is_finite()
					|| !value.im.is_finite()
				{
					return Err(CfdError::InvalidInput("malformed history row recipe"));
				}
				let scaled = -node.quadrature_weight() * value;
				if !scaled.re.is_finite() || !scaled.im.is_finite() {
					return Err(CfdError::InvalidInput("history row scaling overflow"));
				}
				self.buffer.push(SparseEntry {
					row,
					column: node.node_block().start + column,
					ordinal: ordinal
						+ u64::try_from(q + 1 + count)
							.map_err(|_| CfdError::InvalidInput("temporal ordinal"))?,
					value: scaled,
				});
				count += 1;
				Ok(())
			})
	}
}
impl<D: HistoryRowDynamics + ?Sized> Iterator for HistoryRows<'_, '_, D> {
	type Item = Result<SparseEntry, CfdError>;
	fn next(&mut self) -> Option<Self::Item> {
		if self.failed {
			return None;
		}
		loop {
			if let Some(entry) = self.buffer.get(self.offset).copied() {
				self.offset += 1;
				return Some(Ok(entry));
			}
			let row = self.range.next()?;
			if let Err(error) = self.fill(row) {
				self.failed = true;
				return Some(Err(error));
			}
		}
	}
}
