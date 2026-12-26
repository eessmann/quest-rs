//! Warm execution of a prepared matching transform in the CFD solver's standard layout.
//! Build with `cargo build --release --locked -p quest-rs --features qsvt,mpi
//! --example qsvt_matching_timing`. Pass 1 for CPU or 2 or 4 for a supervised MPI run.
//! Keep the binary from each revision and alternate their order over repeated pairs
//! on the same quiet host with `OMP_NUM_THREADS=1`. Compare paired median times.
//!
//! The clock covers a complete forward apply, including admission. State initialization,
//! probability checks, rank synchronization and the maximum over ranks are outside it.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "fixed 32 by 32 grid and bounded phase and sample counts"
)]

#[cfg(all(feature = "mpi", quest_native_mpi))]
#[path = "support/mpi.rs"]
mod coordination;

use quest::qsvt::source_transform::{Applied, Controls, TransformLimits};
use quest::{Complex64 as C, Environment};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsvt::{
	NumericalPolicy,
	matching::MatchingEncoding,
	replay::{ReplayEncoding, ReplayTransform, TransformSchedule},
};
use std::time::Instant;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const WARMUPS: usize = 1;
const SAMPLES: usize = 3;

/// Complex five-point stencil with open boundaries, one matrix and no selectors.
fn workload(degree: u32) -> Result<(MatchingEncoding, TransformSchedule)> {
	const SIDE: usize = 32;
	const N: usize = SIDE * SIDE;
	let mut entries = Vec::with_capacity(5 * N);
	for i in 0..N {
		entries.push((i, i, C::new(4., 0.125)));
		if i % SIDE != 0 {
			entries.push((i, i - 1, C::new(-1., 0.2)));
			entries.push((i - 1, i, C::new(-0.9, -0.1)));
		}
		if i >= SIDE {
			entries.push((i, i - SIDE, C::new(-1.1, 0.)));
			entries.push((i - SIDE, i, C::new(-1., 0.05)));
		}
	}
	let stencil =
		SparseMatrix::from_triplets(N, N, SparseFormat::Csr, entries, SparseLimits::default())?;
	let policy = NumericalPolicy::default();
	let model = MatchingEncoding::from_sparse(&stencil, policy)?;
	let phases = (0..=degree)
		.map(|k| 0.63_f64.mul_add(f64::from(k), 0.4).cos())
		.collect();
	let schedule = TransformSchedule::from_parts(model.descriptor()?, phases, -0.7, policy)?;
	Ok((model, schedule))
}

fn timed(run: impl FnOnce() -> quest::qsvt::Result<Applied>) -> Result<(u64, usize)> {
	let start = Instant::now();
	let applied = run()?;
	let elapsed = u64::try_from(start.elapsed().as_nanos())?;
	Ok((elapsed, applied.telemetry.source_queries))
}

fn measure(
	ranks: usize,
	rank: usize,
	width: usize,
	degree: u32,
	mut run: impl FnMut() -> Result<(u64, usize, f64)>,
) -> Result {
	let mut samples = Vec::with_capacity(SAMPLES);
	let mut queries = None;
	for iteration in 0..WARMUPS + SAMPLES {
		let (ns, count, probability) = run()?;
		if !probability.is_finite() || (probability - 1.).abs() > 1e-10 {
			return Err("transform did not preserve total probability".into());
		}
		if queries.replace(count).is_some_and(|last| last != count) {
			return Err("query count changed between runs".into());
		}
		if iteration >= WARMUPS {
			samples.push(ns);
		}
	}
	if rank == 0 {
		let mut sorted = samples.clone();
		sorted.sort_unstable();
		let median = sorted.get(SAMPLES / 2).ok_or("no timings")?;
		let count = queries.ok_or("no applies")?;
		println!(
			"ranks={ranks} width={width} degree={degree} queries={count} warmups={WARMUPS} samples_ns={samples:?} median_ns={median}"
		);
	}
	Ok(())
}

fn cpu() -> Result {
	let degree = 51;
	let (model, schedule) = workload(degree)?;
	let transform = ReplayTransform::from_schedule(model, schedule, NumericalPolicy::default())?;
	let env = Environment::builder().build()?;
	let mut prepared = env.prepare_matching_transform(&transform, TransformLimits::default())?;
	let count = prepared.num_qubits();
	let mut register = env.state_vector(count)?;
	measure(1, 0, count.get(), degree, || {
		register.init_zero()?;
		let (ns, queries) = timed(|| prepared.apply(&mut register, false, Controls::NONE))?;
		Ok((ns, queries, register.total_probability()?))
	})
}

#[cfg(all(feature = "mpi", quest_native_mpi))]
fn distributed() -> Result {
	use quest::collective::{CollectiveEnvironment, MpiRuntime};
	use quest_qsvt::matching::{CyclicPartition, MatchingShard};

	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(comm.size())?;
	let ranks = usize::try_from(comm.size())?;
	let rank = usize::try_from(comm.rank())?;
	let degree = 25;
	let (model, schedule) = workload(degree)?;
	let shard = MatchingShard::from_encoding(
		&model,
		CyclicPartition::new(rank, ranks)?,
		NumericalPolicy::default(),
	)?;
	let env = CollectiveEnvironment::builder(&comm).build()?;
	let mut prepared =
		env.prepare_matching_transform(shard, schedule, TransformLimits::default())?;
	let count = prepared.num_qubits();
	let mut register = env.state_vector_local(count)?;
	measure(ranks, rank, count.get(), degree, || {
		register.init_zero()?;
		coordination::barrier(&comm)?;
		let (ns, queries) = timed(|| prepared.apply(&mut register, false, Controls::NONE))?;
		let slowest = coordination::gather(&comm, ns)?
			.into_iter()
			.max()
			.ok_or("no ranks")?;
		Ok((slowest, queries, register.total_probability()?))
	})
}

fn main() -> Result {
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	if std::env::var_os("QUEST_TIMING_RANK").is_some() {
		return distributed();
	}
	match std::env::args().nth(1).as_deref() {
		Some("1") => cpu(),
		#[cfg(all(feature = "mpi", quest_native_mpi))]
		Some(value @ ("2" | "4")) => {
			let status = quest_test_support::mpi::MpiTest::new(
				value.parse()?,
				std::time::Duration::from_secs(180),
			)?
			.env("QUEST_TIMING_RANK", "1")
			.status()?;
			if !status.success() {
				return Err(format!("MPI measurement failed with {status}").into());
			}
			Ok(())
		}
		_ => Err("pass 1 for CPU or 2 or 4 with MPI enabled".into()),
	}
}
