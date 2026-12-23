//! Fixtures and the one differential every prepared source and its transform run.
//!
//! The expected state never comes from a native owner: a portable reference acts on
//! each block of the whole register that a layout selects.
#![allow(
	dead_code,
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "each test binary uses a subset, over registers of at most 512 amplitudes"
)]
use googletest::prelude::*;
use quest::collective::{ExecutionContext, Operation};
use quest::qsvt::source_transform::{Controls, ExecutionEnvelope};
use quest::{Complex64, Environment, QubitCount, Register, StateVector};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::{
	CyclicPartition, MatchingEncoding, MatchingShard, NumericalPolicy, ReplayEncoding,
	portfolio::{PortfolioLimits, WeightedLcu},
	replay_transform::ReplayTransform,
};
use std::ops::Range;

const CHILD: &str = "QUEST_PREPARED_SOURCE_TEST";
pub const TOLERANCE: f64 = 2e-12;
/// The degree of [`transform`].
pub const DEGREE: usize = 3;

/// Run `body` in a process of its own: `QuEST` starts at most once per process.
pub fn isolated(name: &str, body: impl FnOnce(&Environment) -> Result<()>) -> Result<()> {
	if std::env::var(CHILD).as_deref() == Ok(name) {
		return body(&Environment::builder().build()?);
	}
	let output = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env(CHILD, name)
		.output()?;
	verify_that!(output.status.success(), eq(true)).with_failure_message(|| {
		format!(
			"{}\n{}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		)
	})
}

/// Run `body` on each number of ranks in turn, in processes of its own.
#[cfg(all(feature = "mpi", quest_native_mpi))]
pub fn on_ranks(
	name: &str,
	ranks: &[usize],
	body: impl FnOnce(&quest::collective::MpiCommunicator<'_>) -> Result<()>,
) -> Result<()> {
	use quest_test_support::mpi::{MpiTest, assert_rank_count};
	if std::env::var(CHILD).as_deref() == Ok(name) {
		let runtime = quest::collective::MpiRuntime::initialize()?;
		let world = runtime.world()?;
		assert_rank_count(world.size())?;
		return body(&world);
	}
	for &ranks in ranks {
		let output = MpiTest::new(ranks, std::time::Duration::from_secs(120))?
			.args(["--exact", name, "--nocapture", "--test-threads=1"])
			.env(CHILD, name)
			.output()?;
		verify_that!(output.status.success(), eq(true)).with_failure_message(|| {
			format!(
				"{ranks} ranks\n{}\n{}",
				String::from_utf8_lossy(&output.stdout),
				String::from_utf8_lossy(&output.stderr)
			)
		})?;
	}
	Ok(())
}

/// The entries of a 2×3 matrix with a complex dense row, so that its completion pads
/// both sides.
pub fn entries(ordinal: u32, scale: f64) -> Vec<(usize, usize, Complex64)> {
	let index = f64::from(ordinal);
	vec![
		(0, 0, Complex64::new(1. + index, 1.) * scale),
		(0, 1, Complex64::new(-1., index) * scale),
		(0, 2, Complex64::new(0.3, 2. + index) * scale),
		(1, 0, Complex64::new(0.2, 0.) * scale),
	]
}
/// The matching of [`entries`].
pub fn matching(ordinal: u32, scale: f64) -> Result<MatchingEncoding> {
	let matrix = SparseMatrix::from_triplets(
		2,
		3,
		SparseFormat::Csr,
		entries(ordinal, scale),
		SparseLimits::default(),
	)?;
	Ok(MatchingEncoding::from_sparse(
		&matrix,
		NumericalPolicy::default(),
	)?)
}
/// Weights, with the arguments of [`entries`]: three terms, or five of which one has
/// weight zero and one underflows with its scale.
pub fn weights(edge: bool) -> Vec<(Complex64, u32, f64)> {
	let mut weights = vec![
		(Complex64::new(0., 2.), 0, 1.),
		(Complex64::new(-0.25, 0.), 1, 1.),
		(Complex64::new(0.1, -0.2), 2, 1.),
	];
	if edge {
		weights.insert(1, (Complex64::new(0., 0.), 3, 1.));
		weights.push((Complex64::new(0., 1e-320), 4, 1e-100));
	}
	weights
}
pub fn terms(edge: bool) -> Result<Vec<(Complex64, MatchingEncoding)>> {
	let terms = weights(edge)
		.into_iter()
		.map(|(weight, ordinal, scale)| Ok((weight, matching(ordinal, scale)?)))
		.collect::<Result<Vec<_>>>()?;
	if edge {
		let (weight, tiny) = &terms[4];
		verify_that!(weight.norm() * tiny.normalization().get(), eq(0.))?;
	}
	Ok(terms)
}
pub fn weighted_sum(
	terms: Vec<(Complex64, MatchingEncoding)>,
) -> Result<WeightedLcu<MatchingEncoding>> {
	Ok(WeightedLcu::new(terms, PortfolioLimits::default())?)
}
/// A degree-three transform with four distinct projector phases.
pub fn transform<E: ReplayEncoding>(encoding: E) -> Result<ReplayTransform<E>> {
	let phases = PhaseSequence::<WxSymmetric>::builder(vec![0.12, -0.3, -0.3, 0.12]).build()?;
	Ok(ReplayTransform::new(
		encoding,
		phases,
		NumericalPolicy::default(),
	)?)
}
pub fn shard(encoding: &MatchingEncoding, rank: usize, ranks: usize) -> Result<MatchingShard> {
	Ok(MatchingShard::from_encoding(
		encoding,
		CyclicPartition::new(rank, ranks)?,
		NumericalPolicy::default(),
	)?)
}

/// Physical places on a register, with one spectator that may carry an outer control.
#[derive(Clone)]
pub struct Layout {
	pub count: QubitCount,
	pub targets: Vec<usize>,
	pub selectors: Vec<usize>,
	pub response: usize,
	pub outer: usize,
}
impl Layout {
	/// The physical qubit of each logical source qubit.
	pub fn source(&self) -> Vec<usize> {
		[self.targets.as_slice(), &self.selectors].concat()
	}
	/// [`Self::source`], then the response.
	pub fn transform(&self) -> Vec<usize> {
		[self.source().as_slice(), &[self.response]].concat()
	}
	/// No outer control, and the spectator's control both ways.
	pub fn controls(&self) -> Result<[Controls; 3]> {
		let bit = 1 << self.outer;
		Ok([
			Controls::NONE,
			Controls::new(bit, 0)?,
			Controls::new(bit, bit)?,
		])
	}
}
/// The nine-qubit layout of the weighted sums.
pub fn weighted_layout() -> Result<Layout> {
	Ok(Layout {
		count: QubitCount::new(9)?,
		targets: vec![2, 0, 4, 1, 5],
		selectors: vec![8, 3],
		response: 7,
		outer: 6,
	})
}

/// A normalized state without a zero or a repeated block.
pub fn state(count: QubitCount) -> Vec<Complex64> {
	let mut state: Vec<_> = (0_u32..)
		.take(1 << count.get())
		.map(|i| Complex64::new(f64::from(i % 13) - 6.5, f64::from(i % 7) - 3.))
		.collect();
	let norm = state.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt();
	for amplitude in &mut state {
		*amplitude /= norm;
	}
	state
}
/// Apply `reference` to each block of `layout`'s qubits whose spectators satisfy
/// `controls`, leaving the other blocks alone.
pub fn lift(
	state: &mut [Complex64],
	layout: &[usize],
	controls: Controls,
	mut reference: impl FnMut(&mut [Complex64]) -> quest_qsvt::Result<()>,
) -> Result<()> {
	let active: usize = layout.iter().map(|&qubit| 1 << qubit).sum();
	let place = |logical: usize| -> usize {
		layout
			.iter()
			.enumerate()
			.filter(|&(position, _)| logical >> position & 1 == 1)
			.map(|(_, &qubit)| 1 << qubit)
			.sum()
	};
	for spectators in (0..state.len())
		.filter(|basis| basis & active == 0 && basis & controls.mask() == controls.value())
	{
		let mut block: Vec<_> = (0..1 << layout.len())
			.map(|logical| state[spectators | place(logical)])
			.collect();
		reference(&mut block)?;
		for (logical, amplitude) in block.into_iter().enumerate() {
			state[spectators | place(logical)] = amplitude;
		}
	}
	Ok(())
}

/// The amplitudes a context's register holds here, and where they start.
pub trait Amplitudes {
	fn range(&self) -> Range<usize>;
	fn load(&mut self, state: &[Complex64]) -> Result<()>;
	fn read(&self) -> Result<Vec<Complex64>>;
	/// Whether this process holds its part of `expected`.
	fn holds(&self, expected: &[Complex64], tolerance: f64) -> Result<bool> {
		Ok(self
			.read()?
			.iter()
			.zip(&expected[self.range()])
			.all(|(actual, expected)| (*actual - *expected).norm() <= tolerance))
	}
}
impl Amplitudes for Register<'_, StateVector> {
	fn range(&self) -> Range<usize> {
		0..self.deployment().local_amplitudes()
	}
	fn load(&mut self, state: &[Complex64]) -> Result<()> {
		Ok(self.init_pure(state)?)
	}
	fn read(&self) -> Result<Vec<Complex64>> {
		Ok(self.amplitudes(0, self.range().len())?)
	}
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
impl Amplitudes for quest::collective::CollectiveRegister<'_, '_, '_> {
	fn range(&self) -> Range<usize> {
		let local = self.deployment().local_amplitudes();
		let start = self.deployment().rank() * local;
		start..start + local
	}
	fn load(&mut self, state: &[Complex64]) -> Result<()> {
		Ok(self.write_local_amplitudes(0, &state[self.range()])?)
	}
	fn read(&self) -> Result<Vec<Complex64>> {
		Ok(self.read_local_amplitudes(0, self.range().len())?)
	}
}

/// Compare every apply with the lifted reference, in both orientations and under each
/// of the layout's controls; undo it again; and check that nothing stays charged.
/// `inspect` sees what each apply returned.
pub fn differential<R: Amplitudes, T>(
	register: &mut R,
	(count, layout, controls): (QubitCount, &[usize], [Controls; 3]),
	reference: impl Fn(&mut [Complex64], bool) -> quest_qsvt::Result<()>,
	allocated: impl Fn() -> usize,
	mut apply: impl FnMut(&mut R, bool, Controls) -> quest::qsvt::Result<T>,
	mut inspect: impl FnMut(T) -> Result<()>,
) -> Result<()> {
	let initial = state(count);
	for controls in controls {
		for adjoint in [false, true] {
			let mut expected = initial.clone();
			lift(&mut expected, layout, controls, |block| {
				reference(block, adjoint)
			})?;
			register.load(&initial)?;
			let bytes = allocated();
			inspect(apply(register, adjoint, controls)?)?;
			verify_that!(register.holds(&expected, TOLERANCE)?, eq(true))
				.with_failure_message(|| format!("adjoint {adjoint} under {controls:?}"))?;
			inspect(apply(register, !adjoint, controls)?)?;
			verify_that!(register.holds(&initial, TOLERANCE)?, eq(true))
				.with_failure_message(|| format!("undoing adjoint {adjoint} under {controls:?}"))?;
			verify_that!(allocated(), eq(bytes))?;
		}
	}
	Ok(())
}

/// The error of an apply that must be rejected, after checking that it left the register
/// and the ledger as they were.
pub fn rejection<R: Amplitudes, T>(
	register: &mut R,
	allocated: impl Fn() -> usize,
	apply: impl FnOnce(&mut R) -> quest::qsvt::Result<T>,
) -> Result<quest::qsvt::Error> {
	let before = register.read()?;
	let bytes = allocated();
	let error = apply(register)
		.err()
		.or_fail()
		.with_failure_message(|| "the call was admitted".to_owned())?;
	verify_that!(register.read()? == before, eq(true))?;
	verify_that!(allocated(), eq(bytes))?;
	Ok(error)
}

type Component = fn(&mut ExecutionEnvelope) -> &mut usize;
/// Each component of an envelope, under the name its rejection carries.
pub const COMPONENTS: [(&str, Component); 7] = [
	("rank work", |e| &mut e.rank_work),
	("aggregate work", |e| &mut e.aggregate_work),
	("native dispatches", |e| &mut e.native_dispatches),
	("control calls", |e| &mut e.control_calls),
	("rank application bytes", |e| &mut e.rank_application_bytes),
	("aggregate application bytes", |e| {
		&mut e.aggregate_application_bytes
	}),
	("live peak bytes", |e| &mut e.live_peak_bytes),
];

/// The sequence number the context's next step takes, which this one consumes.
pub fn next_sequence<C: ExecutionContext>(context: &C) -> quest::Result<u64> {
	context.step(Operation::ReserveExternalBytes, &[], |step| {
		step.commit((), |(), effect| Ok(effect.sequence().get()))
	})
}
