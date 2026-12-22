#![cfg(all(feature = "qsvt-io", feature = "mpi", quest_native_mpi))]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	reason = "Small independent native differential plus collective assertions"
)]
#[path = "../examples/support/mpi.rs"]
mod support;
use quest::{
	Complex64, MemoryBudget, QubitCount,
	collective::{CollectiveEnvironment, MpiRuntime},
	qsvt::{
		matching::preprocess::{ProducerLimits, produce_matching},
		persisted_matching::{PersistenceLimits, load_matching, publish_produced},
		replay_native::CollectiveReplayGateExecutor,
	},
};
use quest_qsvt::{MatchingEncoding, NumericalPolicy, ReplayKind};
use std::path::PathBuf;
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
#[allow(
	clippy::too_many_lines,
	reason = "Self-launching bounded MPI lifecycle fixture exercises collective sequence and full register differentials"
)]
fn persisted_matching_loads_and_restarts_collectively() -> TestResult {
	if std::env::var("QUEST_RESOURCE_CHILD").is_err() {
		let mut canonical = None;
		let base =
			std::env::temp_dir().join(format!("quest-persisted-restart-{}", std::process::id()));
		std::fs::create_dir(&base)?;
		for (ranks, split) in [(1, 0), (2, 0), (4, 0), (8, 0), (4, 1)] {
			let directory = base.join(format!("job-{ranks}-{split}"));
			std::fs::create_dir(&directory)?;
			let output = quest_test_support::mpi::MpiTest::new(
				usize::try_from(ranks)?,
				std::time::Duration::from_secs(120),
			)?
			.args([
				"--exact",
				"persisted_matching_loads_and_restarts_collectively",
				"--nocapture",
				"--test-threads=1",
			])
			.env("QUEST_RESOURCE_CHILD", "1")
			.env("QUEST_RESOURCE_SPLIT", split.to_string())
			.env("QUEST_RESOURCE_DIRECTORY", &directory)
			.output()?;
			let stdout = String::from_utf8(output.stdout)?;
			let stderr = String::from_utf8(output.stderr)?;
			assert!(
				output.status.success(),
				"MPI ranks={ranks} split={split}: {stdout}\n{stderr}"
			);
			let identities: Vec<_> = stdout
				.lines()
				.filter_map(|line| line.find("RESOURCE_ID ").and_then(|i| line.get(i..)))
				.collect();
			assert_ne!(identities.len(), 0);
			for identity in &identities {
				if let Some(expected) = &canonical {
					assert_eq!(identity, expected);
				} else {
					canonical = Some((*identity).to_owned());
				}
			}
			eprintln!(
				"Persisted load ranks={ranks} split={split}: {}",
				identities[0]
			);
		}
		// Explicit change of producer rank count to restart rank count, with 8 fixed logical buckets.
		let restart = base.join("rank-restart");
		std::fs::create_dir(&restart)?;
		for (ranks, mode) in [
			(4, "publish"),
			(2, "restart"),
			(8, "restart"),
			(3, "reject"),
		] {
			let output = quest_test_support::mpi::MpiTest::new(
				usize::try_from(ranks)?,
				std::time::Duration::from_secs(120),
			)?
			.args([
				"--exact",
				"persisted_matching_loads_and_restarts_collectively",
				"--nocapture",
				"--test-threads=1",
			])
			.env("QUEST_RESOURCE_CHILD", "1")
			.env("QUEST_RESOURCE_SPLIT", "0")
			.env("QUEST_RESOURCE_MODE", mode)
			.env("QUEST_RESOURCE_DIRECTORY", &restart)
			.output()?;
			assert!(
				output.status.success(),
				"Restart {ranks} {mode}: {} {}",
				String::from_utf8_lossy(&output.stdout),
				String::from_utf8_lossy(&output.stderr)
			);
			eprintln!("Persisted producer/restart ranks={ranks} mode={mode}: passed");
		}
		std::fs::remove_dir_all(base)?;
		return Ok(());
	}
	let runtime = MpiRuntime::initialize()?;
	let world = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(world.size())?;
	let split = std::env::var("QUEST_RESOURCE_SPLIT")?.parse::<usize>()?;
	let comm = if split == 1 {
		world.split_power_of_two(2)?
	} else {
		world.duplicate()?
	};
	let rank = usize::try_from(comm.rank())?;
	let parts = usize::try_from(comm.size())?;
	let mut directory = PathBuf::from(std::env::var("QUEST_RESOURCE_DIRECTORY")?);
	if split == 1 {
		directory = directory.join(format!("group-{}", usize::try_from(world.rank())? / 2));
		if rank == 0 {
			std::fs::create_dir(&directory)?;
		}
	}
	support::barrier(&comm)?;
	let limits = PersistenceLimits {
		io: quest_qsvt_io::sharded_matching::ShardIoLimits {
			chunk_records: 2,
			max_buffer_bytes: 32768,
			max_manifest_bytes: 262_144,
			max_buckets: 16,
			max_records: 32,
			max_file_bytes: 1_048_576,
		},
		..PersistenceLimits::default()
	};
	let path = directory.join("manifest.json");
	let mode = std::env::var("QUEST_RESOURCE_MODE").unwrap_or_default();
	if mode == "reject" {
		assert!(load_matching(&comm, &path, &directory, limits).is_err());
		return Ok(());
	}
	if mode != "restart" {
		let input = (10..14_u64)
			.filter(|&ordinal| usize::try_from(ordinal).is_ok_and(|o| o % parts == rank))
			.map(|ordinal| {
				let (row, column, value) = match ordinal {
					10 => (0, 0, Complex64::new(1.0, 1.0)),
					11 => (0, 1, Complex64::new(-1.0, 0.0)),
					12 => (0, 2, Complex64::new(0.0, 2.0)),
					_ => (1, 0, Complex64::new(0.2, 0.0)),
				};
				Ok(quest_numerics::sparse_stream::SparseEntry {
					row,
					column,
					ordinal,
					value,
				})
			});
		let produced = produce_matching(&comm, 2, 3, input, ProducerLimits::default())?;

		let rejected = directory.join("budget-rejected");
		if rank == 0 {
			std::fs::create_dir(&rejected)?;
		}
		support::barrier(&comm)?;
		let publication_scratch = 16
			* (size_of::<quest_qsvt_io::sharded_matching::MatchingBucketReceipt>() + 64)
			+ limits.io.max_buffer_bytes;
		assert!(
			publish_produced(
				&comm,
				&produced,
				&rejected,
				rejected.join("manifest.json"),
				8,
				PersistenceLimits {
					max_bytes: publication_scratch,
					..limits
				}
			)
			.is_err()
		);
		assert!(!rejected.join("manifest.json").exists());
		// An owner IO failure never publishes a manifest.
		let failed_owner = if rank == 0 {
			directory.join("absent-owner")
		} else {
			rejected
		};
		let failed_manifest = directory.join("failed-owner.json");
		assert!(
			publish_produced(&comm, &produced, failed_owner, &failed_manifest, 8, limits).is_err()
		);
		assert!(!failed_manifest.exists());
		publish_produced(&comm, &produced, &directory, &path, 8, limits)?;
		drop(produced);
	}
	let loaded = load_matching(&comm, &path, &directory, limits)?;
	assert!(
		loaded
			.shard()
			.records()
			.iter()
			.all(|r| r.column().source % parts == rank)
	);
	assert!(loaded.retained_bytes() < 16_384);
	let targets = [3, 0, 2, 1, 4];
	// An independent serial construction, applied by the direct kernel, is the reference.
	let sparse = quest_numerics::SparseMatrix::from_triplets(
		2,
		3,
		quest_numerics::SparseFormat::Csr,
		vec![
			(0, 0, Complex64::new(1.0, 1.0)),
			(0, 1, Complex64::new(-1.0, 0.0)),
			(0, 2, Complex64::new(0.0, 2.0)),
			(1, 0, Complex64::new(0.2, 0.0)),
		],
		quest_numerics::SparseLimits::default(),
	)?;
	let reference = MatchingEncoding::from_sparse(&sparse, NumericalPolicy::default())?;
	let environment = CollectiveEnvironment::builder(&comm)
		.memory_budget(MemoryBudget::new(8_388_608))
		.build()?;
	let mut register = environment.state_vector_local(QubitCount::new(7)?)?;
	let mut primitive = CollectiveReplayGateExecutor::new(&register)?;
	// Identity and malformed primitive checks do not mutate the initial state.
	register.init_zero()?;
	let initial_zero =
		register.read_local_amplitudes(0, register.deployment().local_amplitudes())?;
	assert!(
		primitive
			.apply(
				&mut register,
				quest_qsvt::ReplayGate {
					kind: ReplayKind::Ry(f64::NAN),
					target: Some(0),
					control_mask: 0,
					control_value: 0
				}
			)
			.is_err()
	);
	assert!(
		primitive
			.apply(
				&mut register,
				quest_qsvt::ReplayGate {
					kind: ReplayKind::X,
					target: Some(0),
					control_mask: 1,
					control_value: 1
				}
			)
			.is_err()
	);
	assert_eq!(
		register.read_local_amplitudes(0, initial_zero.len())?,
		initial_zero
	);
	let mut narrow = environment.state_vector_local(QubitCount::new(6)?)?;
	assert!(
		primitive
			.apply(
				&mut narrow,
				quest_qsvt::ReplayGate {
					kind: ReplayKind::X,
					target: Some(0),
					control_mask: 0,
					control_value: 0
				}
			)
			.is_err()
	);
	drop(narrow);
	drop(primitive);
	let mut fused = environment.prepare_matching(
		loaded.shard().clone(),
		QubitCount::new(7)?,
		targets.to_vec(),
	)?;
	let local = register.deployment().local_amplitudes();
	let start = rank * local;
	let state: Vec<_> = (0..128_u32)
		.map(|i| Complex64::new(f64::from(i % 13) - 6.0, f64::from(i % 7) - 3.0))
		.collect();
	let norm = state.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt();
	let state: Vec<_> = state.into_iter().map(|v| v / norm).collect();
	for outer_value in [0, 1 << 6] {
		for adjoint in [false, true] {
			let mut expected = state.clone();
			for spectator in [0, 1 << 5] {
				let physical = |index: usize| {
					targets
						.iter()
						.enumerate()
						.fold(outer_value | spectator, |basis, (bit, target)| {
							basis | (((index >> bit) & 1) << target)
						})
				};
				let mut block: Vec<_> = (0..32).map(|index| state[physical(index)]).collect();
				reference.apply_reference(&mut block, adjoint, NumericalPolicy::default())?;
				for (index, value) in block.into_iter().enumerate() {
					expected[physical(index)] = value;
				}
			}
			register.write_local_amplitudes(0, &state[start..start + local])?;
			fused.apply(&mut register, adjoint, 1 << 6, outer_value)?;
			for (actual, expected) in register
				.read_local_amplitudes(0, local)?
				.iter()
				.zip(&expected[start..start + local])
			{
				assert!((*actual - *expected).norm() < 3e-12);
			}
		}
	}
	assert!(
		load_matching(
			&comm,
			&path,
			&directory,
			PersistenceLimits {
				max_work: 1,
				..limits
			}
		)
		.is_err()
	);
	assert!(
		load_matching(
			&comm,
			&path,
			&directory,
			PersistenceLimits {
				max_communication_bytes: 0,
				..limits
			}
		)
		.is_err()
	);
	// File replacement cannot change the already owned records. A new load rejects it.
	if mode.is_empty() {
		let owned = loaded.shard().records().to_vec();
		let malformed = directory.join("matching-0000000000000000.h5");
		let original = if rank == 0 {
			let bytes = std::fs::read(&malformed)?;
			std::fs::write(&malformed, b"malformed matching bucket")?;
			Some(bytes)
		} else {
			None
		};
		support::barrier(&comm)?;
		assert!(load_matching(&comm, &path, &directory, limits).is_err());
		if let Some(bytes) = original {
			std::fs::write(&malformed, bytes)?;
		}
		support::barrier(&comm)?;
		if rank == 0 {
			std::fs::remove_file(malformed)?;
		}

		support::barrier(&comm)?;
		assert!(load_matching(&comm, &path, &directory, limits).is_err());
		assert_eq!(loaded.shard().records(), owned);
	}
	if rank == 0 {
		println!(
			"RESOURCE_ID {}:{}",
			loaded.header().source_identity,
			loaded.header().record_digest
		);
	}
	Ok(())
}
