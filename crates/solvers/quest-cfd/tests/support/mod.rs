//! Amplitude recipes and coordinate observables that count their queries, declare any cost and
//! can misbehave.
#![allow(
	dead_code,
	reason = "Every test binary compiles this module and uses its own part of it"
)]
use quest_cfd::{
	CfdError,
	histories::stream_history::{HistoryRowDynamics, HistoryStreamLimits, TemporalHistoryRecipe},
	histories::temporal_layout::{TemporalGrid, TemporalLayout},
	readout::coordinate_values::{AmplitudeRecipe, CoordinateObservable, DataIdentity, QueryCosts},
	readout::probability_observation::DiagonalRange,
};
use quest_numerics::Complex64;
use std::cell::Cell;

/// The cheapest declaration every consumer accepts.
pub const FREE: QueryCosts = QueryCosts {
	retained_bytes: 0,
	query_bytes: 0,
	query_work: 1,
};

/// `dimension` coordinates that never change, so a history over them is exact.
pub struct Still {
	pub dimension: usize,
}
impl HistoryRowDynamics for Still {
	fn dimension(&self) -> usize {
		self.dimension
	}
	fn max_row_entries(&self) -> usize {
		0
	}
	fn retained_bytes(&self) -> Result<usize, CfdError> {
		Ok(0)
	}
	fn row_query_bytes(&self) -> usize {
		0
	}
	fn row_query_work(&self) -> usize {
		1
	}
	fn visit_row(
		&self,
		_: f64,
		_: usize,
		_: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		Ok(())
	}
	fn source_entry(&self, _: f64, _: usize) -> Result<Complex64, CfdError> {
		Ok(Complex64::new(0., 0.))
	}
}
/// The layout of every history of `dimension` coordinates on a temporal grid.
pub fn layout(dimension: usize, grid: &TemporalGrid) -> Result<TemporalLayout, CfdError> {
	Ok(
		TemporalHistoryRecipe::new(&Still { dimension }, grid, HistoryStreamLimits::default())?
			.layout(),
	)
}

/// An amplitude recipe backed by a closure. Its identity is the test's `label`, so a test that
/// changes the data behind an unchanged identity is lying on purpose.
pub struct TestRecipe<F> {
	pub dimension: usize,
	pub costs: QueryCosts,
	pub label: u64,
	queries: Cell<usize>,
	amplitude: F,
}
impl<F: Fn(usize) -> Result<Complex64, CfdError>> TestRecipe<F> {
	pub const fn new(dimension: usize, amplitude: F) -> Self {
		Self {
			dimension,
			costs: FREE,
			label: 0,
			queries: Cell::new(0),
			amplitude,
		}
	}
	pub const fn costing(mut self, costs: QueryCosts) -> Self {
		self.costs = costs;
		self
	}
	pub const fn queries(&self) -> usize {
		self.queries.get()
	}
}
impl<F: Fn(usize) -> Result<Complex64, CfdError>> AmplitudeRecipe for TestRecipe<F> {
	fn dimension(&self) -> usize {
		self.dimension
	}
	fn costs(&self) -> QueryCosts {
		self.costs
	}
	fn identity(&self) -> DataIdentity {
		DataIdentity::hasher("test-recipe")
			.word(self.label)
			.finish()
	}
	fn amplitude(&self, index: usize) -> Result<Complex64, CfdError> {
		self.queries.set(self.queries.get().saturating_add(1));
		(self.amplitude)(index)
	}
}

/// A coordinate observable backed by a closure, with the same identity rule as [`TestRecipe`].
pub struct TestObservable<F> {
	pub dimension: usize,
	pub costs: QueryCosts,
	pub selection_work: usize,
	pub range: DiagonalRange,
	pub label: u64,
	queries: Cell<usize>,
	value: F,
}
impl<F: Fn(usize) -> Result<Option<f64>, CfdError>> TestObservable<F> {
	pub const fn new(dimension: usize, range: DiagonalRange, value: F) -> Self {
		Self {
			dimension,
			costs: FREE,
			selection_work: 1,
			range,
			label: 0,
			queries: Cell::new(0),
			value,
		}
	}
	pub const fn costing(mut self, costs: QueryCosts) -> Self {
		self.costs = costs;
		self
	}
	pub const fn queries(&self) -> usize {
		self.queries.get()
	}
}
impl<F: Fn(usize) -> Result<Option<f64>, CfdError>> CoordinateObservable for TestObservable<F> {
	fn dimension(&self) -> usize {
		self.dimension
	}
	fn costs(&self) -> QueryCosts {
		self.costs
	}
	fn selection_work(&self) -> usize {
		self.selection_work
	}
	fn identity(&self) -> DataIdentity {
		DataIdentity::hasher("test-observable")
			.word(self.label)
			.finish()
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError> {
		self.queries.set(self.queries.get().saturating_add(1));
		(self.value)(index)
	}
}
