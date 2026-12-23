//! Supervised local two-rank measurement with identical iteration counts on both ranks.
#[cfg(quest_native_mpi)]
#[path = "support/mpi.rs"]
mod coordination;
#[cfg(quest_native_mpi)]
#[path = "support/reuse.rs"]
mod workloads;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(quest_native_mpi)]
mod measurement {
	use super::{Result, coordination, workloads};
	use quest::{
		QubitCount,
		collective::{CollectiveEnvironment, MpiCommunicator, MpiRuntime},
		dispatch_recipe::GateRecipeLibrary,
	};
	use std::time::Instant;

	const WARMUP: usize = 10;
	const SAMPLES: usize = 101;

	// All ranks finish their local checks before any enters the next collective step.
	fn agree<T, E: Into<Box<dyn std::error::Error>>>(
		comm: &MpiCommunicator<'_>,
		local: std::result::Result<T, E>,
	) -> Result<T> {
		let success = coordination::all(comm, local.is_ok())?;
		let value = local.map_err(Into::into)?;
		if !success {
			return Err("peer failed a local check".into());
		}
		Ok(value)
	}

	fn sample<T>(
		comm: &MpiCommunicator<'_>,
		samples: &mut Vec<u64>,
		operation: impl FnOnce() -> quest::Result<T>,
	) -> Result {
		coordination::barrier(comm)?;
		let start = Instant::now();
		let output = operation();
		let ns = start.elapsed().as_nanos();
		drop(std::hint::black_box(output?));
		let times = coordination::gather(comm, agree(comm, u64::try_from(ns))?)?;
		samples.push(times.into_iter().max().ok_or("no ranks")?);
		Ok(())
	}

	fn summarize(comm: &MpiCommunicator<'_>, name: &str, values: &mut [u64]) -> Result {
		let measured = values.get_mut(WARMUP..).ok_or("missing warmup")?;
		measured.sort_unstable();
		let median = measured.get(SAMPLES / 2).ok_or("missing median")?;
		let low = measured.first().ok_or("missing minimum")?;
		let high = measured.last().ok_or("missing maximum")?;
		if comm.rank() == 0 {
			println!("{name} median_ns={median} range_ns={low}..{high}");
		}
		Ok(())
	}

	pub fn run() -> Result {
		let runtime = MpiRuntime::initialize()?;
		let comm = runtime.world()?;
		agree(
			&comm,
			quest_test_support::mpi::assert_rank_count(comm.size()),
		)?;
		let topology = comm.shared_memory_topology()?;
		if !coordination::all(&comm, topology.local_size == 2)? {
			return Err("two ranks on one host required".into());
		}
		let env = CollectiveEnvironment::builder(&comm).build()?;
		let mut state = env.state_vector_local(QubitCount::new(3)?)?;
		let deployment = state.deployment();
		let local = deployment.local_amplitudes();
		if !coordination::all(&comm, deployment.is_distributed() && local == 4)? {
			return Err("expected four amplitudes per rank".into());
		}
		let offset = agree(
			&comm,
			deployment.rank().checked_mul(local).ok_or("rank overflow"),
		)?;
		let baseline = env.view().allocated_bytes();
		if comm.rank() == 0 {
			println!("warmup={WARMUP} samples={SAMPLES} deployment={deployment:?}");
		}
		for case in agree(&comm, workloads::cases())? {
			let setup = || case.setup(|plan, store| env.prepare_coherent_with_library(plan, store));
			let prepare = |plan, library: Option<&mut GateRecipeLibrary>| match library {
				Some(store) => env.prepare_coherent_with_library(plan, store),
				None => env.prepare_coherent(plan),
			};
			let (plan, mut library) = setup()?;
			let mut prepared = prepare(plan, library.as_mut())?;
			state.init_plus()?;
			prepared.run(&mut state)?;
			let actual = state.read_local_amplitudes(0, local)?;
			agree(&comm, case.check_amplitudes(offset, &actual))?;
			let report = prepared.preparation_report();
			let delta = env.view().allocated_bytes().checked_sub(baseline);
			agree(&comm, case.check_storage(report, library.as_ref(), delta))?;
			let bytes = library
				.as_ref()
				.map_or(0, GateRecipeLibrary::retained_bytes);
			let owner_bytes =
				coordination::gather(&comm, agree(&comm, u64::try_from(report.retained_bytes))?)?;
			let library_bytes = coordination::gather(&comm, agree(&comm, u64::try_from(bytes))?)?;
			if comm.rank() == 0 {
				println!(
					"{} {report:?} owner_bytes={owner_bytes:?} library_bytes={library_bytes:?}",
					case.name
				);
			}
			let mut runs = Vec::with_capacity(WARMUP + SAMPLES);
			for _ in 0..WARMUP + SAMPLES {
				state.init_plus()?;
				sample(&comm, &mut runs, || prepared.run(&mut state))?;
			}
			drop((prepared, library));
			let mut preparations = Vec::with_capacity(WARMUP + SAMPLES);
			for _ in 0..WARMUP + SAMPLES {
				let (plan, mut library) = setup()?;
				sample(&comm, &mut preparations, || prepare(plan, library.as_mut()))?;
			}
			if !coordination::all(&comm, env.view().allocated_bytes() == baseline)? {
				return Err("ledger did not return to its baseline".into());
			}
			summarize(&comm, "prepare", &mut preparations)?;
			summarize(&comm, "run", &mut runs)?;
		}
		Ok(())
	}
}

#[cfg(quest_native_mpi)]
fn main() -> Result {
	use quest_test_support::mpi::MpiTest;
	use std::time::Duration;
	if std::env::var_os("QUEST_REUSE_RANK").is_some() {
		return measurement::run();
	}
	let status = MpiTest::new(2, Duration::from_secs(60))?
		.env("QUEST_REUSE_RANK", "1")
		.status()?;
	if !status.success() {
		return Err(format!("two-rank measurement failed with {status}").into());
	}
	Ok(())
}

#[cfg(not(quest_native_mpi))]
fn main() -> Result {
	Err("requires a native MPI QuEST installation".into())
}
