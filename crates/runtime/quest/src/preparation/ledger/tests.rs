//! Fixtures and request walks shared with the region execution tests.

mod admission;
mod gates;
mod materialization;
mod matrices;

pub use materialization::ReturnedIds;

use super::*;
use crate::preparation::stamp::tests::fingerprint;
use crate::{Complex64, Environment};
use googletest::prelude::*;
use proptest::test_runner::TestCaseError;
use quest_compile::{Control, ControlState, Gate, MatrixPolicy, QuantumRegionBuilder};

pub const fn inputs(available: usize) -> PreparationInputs {
	PreparationInputs {
		fingerprint: fingerprint(1e-12),
		available,
		gpu: false,
	}
}
fn operator(rows: usize, value: impl Fn(usize, usize) -> f64) -> crate::Result<NumericalOperator> {
	let matrix = faer::Mat::from_fn(rows, rows, |row, col| {
		crate::Complex64::new(value(row, col), 0.0)
	});
	Ok(NumericalOperator::from_view(
		matrix.as_ref(),
		MatrixPolicy::default(),
	)?)
}
fn swap() -> crate::Result<NumericalOperator> {
	operator(2, |row, col| f64::from(row != col))
}

/// A one-qubit oracle body with an X gate.
fn oracle_body() -> crate::Result<OracleFragment> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?)
}
fn numerical_body(matrix: &NumericalOperator) -> crate::Result<OracleFragment> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let (a, b) = (builder.qubit(0)?, builder.qubit(1)?);
	builder.gate(Gate::H, &[a], &[])?;
	builder.numerical(matrix.clone(), &[a], &[Control::new(b, ControlState::Zero)])?;
	Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?)
}
/// Calls the numerical body under a further control: nested profiles.
fn nested_body(inner: &OracleFragment) -> crate::Result<OracleFragment> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let qubits = [builder.qubit(0)?, builder.qubit(1)?];
	builder.oracle(
		inner,
		&qubits,
		&[Control::new(builder.qubit(2)?, ControlState::One)],
	)?;
	Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?)
}

pub struct Fixtures {
	matrices: Vec<NumericalOperator>,
	channels: Vec<Arc<[NumericalOperator]>>,
	oracles: Vec<OracleFragment>,
}
impl Fixtures {
	pub(crate) fn matrix(&self, index: usize) -> &NumericalOperator {
		&self.matrices[index]
	}
	pub(crate) fn channel(&self, index: usize) -> &Arc<[NumericalOperator]> {
		&self.channels[index]
	}
	pub(crate) fn channel_width(&self, index: usize) -> usize {
		self.channels[index][0].num_qubits()
	}
	pub(crate) fn oracle(&self, index: usize) -> &OracleFragment {
		&self.oracles[index]
	}
}
/// No two matrices agree in both width and first element, and no first element is 1:
/// applying a handle to a basis state tells which matrix and profile it was built for.
pub fn fixtures() -> crate::Result<Fixtures> {
	let hadamard = operator(2, |row, col| {
		if row == 1 && col == 1 {
			-std::f64::consts::FRAC_1_SQRT_2
		} else {
			std::f64::consts::FRAC_1_SQRT_2
		}
	})?;
	let diagonal = operator(2, |row, col| match (row, col) {
		(0, 0) => -1.0,
		(1, 1) => 1.0,
		_ => 0.0,
	})?;
	let dense = operator(4, |row, col| f64::from(row == col ^ 3))?;
	let unitary = swap()?.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	let half = std::f64::consts::FRAC_1_SQRT_2;
	let dephasing: Arc<[NumericalOperator]> = Arc::from(vec![
		operator(2, |row, col| if row == col { half } else { 0.0 })?,
		operator(2, |row, col| match (row, col) {
			(0, 0) => half,
			(1, 1) => -half,
			_ => 0.0,
		})?,
	]);
	let swap_channel: Arc<[NumericalOperator]> =
		Arc::from(vec![operator(4, |row, col| f64::from(row == col ^ 3))?]);
	let numerical = numerical_body(&hadamard)?;
	let nested = nested_body(&numerical)?;
	Ok(Fixtures {
		matrices: vec![hadamard, diagonal, dense, unitary],
		channels: vec![dephasing, swap_channel],
		oracles: vec![oracle_body()?, numerical, nested],
	})
}

#[derive(Clone, Debug)]
pub enum Request {
	Matrix(usize, Vec<bool>),
	Channel(usize),
	Reset,
	Oracle(usize, Vec<bool>),
	Scratch(usize),
	Fixed(usize),
}
pub fn request() -> impl proptest::strategy::Strategy<Value = Request> {
	use proptest::prelude::*;
	let profile = || proptest::collection::vec(any::<bool>(), 0..=2);
	prop_oneof![
		(0..4_usize, profile()).prop_map(|(index, profile)| Request::Matrix(index, profile)),
		(0..2_usize).prop_map(Request::Channel),
		Just(Request::Reset),
		(0..3_usize, profile()).prop_map(|(index, profile)| Request::Oracle(index, profile)),
		(0..4096_usize).prop_map(Request::Scratch),
		(0..4096_usize).prop_map(Request::Fixed),
	]
}

pub fn fail(error: impl std::fmt::Display) -> TestCaseError {
	TestCaseError::fail(error.to_string())
}
/// The controls sit above every target, so any fixture fits below them.
pub const WIDTH: usize = 6;
pub const FIRST_CONTROL: usize = 4;

/// Run one property over random walks, each against a CPU or a GPU snapshot: the
/// estimate allows for a device copy whenever the snapshot says GPU.
pub fn check_random_walks<S: proptest::strategy::Strategy>(
	walk: S,
	property: impl Fn(Vec<S::Value>, bool) -> std::result::Result<(), TestCaseError>,
) -> googletest::Result<()> {
	use proptest::test_runner::{Config, TestRunner};
	let mut runner = TestRunner::new(Config {
		cases: 64,
		..Config::default()
	});
	let strategy = (proptest::collection::vec(walk, 0..32), proptest::bool::ANY);
	if let Err(failure) = runner.run(&strategy, |(plan, gpu)| property(plan, gpu)) {
		return fail!("{failure}");
	}
	Ok(())
}

/// Missed-dedup and missing-kind checks: one walk of random requests over every kind,
/// pure admission, then materialization against the estimate. The region walk has the
/// same property in `execution`, with conditionals. It compares with `QuEST`'s storage
/// layout; it does not verify that layout (ADR-0002).
#[gtest]
fn the_estimate_covers_every_materialized_handle_of_its_kind() -> googletest::Result<()> {
	let environment = Environment::builder().build()?;
	let fixtures = fixtures()?;
	check_random_walks(request(), |plan, gpu| {
		let mut snapshot = inputs(usize::MAX);
		snapshot.gpu = gpu;
		let mut requests = Requests::new(&snapshot, WIDTH).map_err(fail)?;
		let mut ids = ReturnedIds::default();
		for request in plan {
			match request {
				Request::Matrix(index, profile) => {
					let id = requests
						.matrix(fixtures.matrix(index), &profile)
						.map_err(fail)?;
					ids.matrix(index, profile, id)?;
				}
				Request::Channel(index) => {
					let id = requests.channel(fixtures.channel(index)).map_err(fail)?;
					ids.channel(index, id)?;
				}
				Request::Reset => ids.reset(requests.reset().map_err(fail)?),
				Request::Oracle(index, profile) => {
					let id = requests
						.oracle(fixtures.oracle(index), &profile)
						.map_err(fail)?;
					ids.oracle(index, profile, id)?;
				}
				Request::Scratch(bytes) => requests.scratch(bytes).map_err(fail)?,
				Request::Fixed(bytes) => requests.fixed(bytes).map_err(fail)?,
			}
		}
		ids.check(requests, &fixtures, &environment, gpu)
	})
}
