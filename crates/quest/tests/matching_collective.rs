#![cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
use googletest::prelude::*;
use quest::collective::{CollectiveEnvironment, MpiRuntime, NodePlacement};
#[path = "../examples/support/mpi.rs"]
mod support;
use quest::{Complex64, MemoryBudget, QubitCount};
use quest_compile::{Control, ControlState, QuantumRegionBuilder};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsvt::{
	FrozenMatchingRecord, MatchingEncoding, MatchingShard, NumericalPolicy, ReplayEncoding,
	materialize_program,
};
use std::ops::{Div, Mul, Sub};

#[path = "matching_collective/buffer_reuse.rs"]
mod buffer_reuse;

#[gtest]
fn collective_matching_shards_route_all_sectors_without_global_storage() -> googletest::Result<()> {
	if std::env::var("QUEST_MATCHING_RANKS").is_err() {
		for (count, split) in [("1", "0"), ("2", "0"), ("4", "0"), ("4", "1"), ("8", "0")] {
			let status = quest_test_support::mpi::MpiTest::new(
				count.parse()?,
				std::time::Duration::from_secs(90),
			)?
			.args([
				"--exact",
				"collective_matching_shards_route_all_sectors_without_global_storage",
				"--nocapture",
				"--test-threads=1",
			])
			.env("QUEST_MATCHING_RANKS", count)
			.env("QUEST_MATCHING_SPLIT", split)
			.status()?;
			expect_true!(status.success());
		}
		return Ok(());
	}
	let runtime = MpiRuntime::initialize()?;
	let world = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(world.size())?;
	{
		let split = std::env::var("QUEST_MATCHING_SPLIT").as_deref() == Ok("1");
		let comm = if split && world.size() >= 4 {
			world.split_power_of_two(2)?
		} else {
			world.duplicate()?
		};
		let environment = CollectiveEnvironment::builder(&comm)
			.memory_budget(MemoryBudget::new(128 * 1024))
			.build()?;
		let sampled = environment.state_vector_local(QubitCount::new(4)?)?;
		expect_eq!(sampled.deployment().is_distributed(), comm.size() > 1);
		expect_eq!(
			sampled.deployment().host_array_bytes(),
			sampled
				.deployment()
				.local_amplitudes()
				.checked_mul(if comm.size() > 1 { 32 } else { 16 })
				.ok_or(quest::Error::Overflow)?
		);
		expect_eq!(sampled.deployment().device_array_bytes(), 0);
		drop(sampled);
		if comm.size() > 1 {
			expect_true!(environment.state_vector(QubitCount::new(12)?).is_err());
			let partitioned = environment.state_vector_local(QubitCount::new(12)?)?;
			expect_eq!(
				partitioned.deployment().local_amplitudes(),
				4096usize
					.checked_div(usize::try_from(comm.size())?)
					.ok_or(quest::Error::Overflow)?
			);
			drop(partitioned);
		}
		let policy = NumericalPolicy::default();
		// A balanced sign flip formerly canceled in the additive FNV digest.
		// Reject it before any native source/state mutation, including split lanes.
		let quarter = std::f64::consts::FRAC_PI_2;
		let positive = (0..4)
			.map(|source| FrozenMatchingRecord::edge(0, source, source ^ 1, 0.0, quarter))
			.collect::<quest_qsvt::Result<Vec<_>>>()?;
		let mut summary = quest_qsvt::RecordCoverage::default();
		for record in &positive {
			summary.add(record)?;
		}
		let header = quest_qsvt::MatchingHeader {
			rows: 4,
			cols: 4,
			system_qubits: 2,
			color_qubits: 0,
			num_colors: 1,
			beta: 1.0,
			alpha: 1.0,
			source_identity: 42,
			record_count: summary.count,
			record_digest: summary.digest,
		};
		let rank = usize::try_from(comm.rank())?;
		let parts = usize::try_from(comm.size())?;
		let part = quest_qsvt::CyclicPartition::new(rank, parts)?;
		let changed = positive
			.into_iter()
			.map(|r| r.column())
			.filter(|c| part.owns(c.source))
			.map(|c| FrozenMatchingRecord::edge(0, c.source, c.destination, 0.0, -quarter))
			.collect::<quest_qsvt::Result<Vec<_>>>()?;
		let baseline = environment.view().allocated_bytes();
		let changed = MatchingShard::from_parts(
			header,
			quest_qsvt::CyclicPartition::new(rank, parts)?,
			changed,
			policy,
		);
		if parts == 1 {
			expect_true!(changed.is_err());
		} else {
			expect_true!(
				environment
					.prepare_matching(changed?, QubitCount::new(5)?, vec![0, 1, 2])
					.is_err()
			);
		}
		expect_eq!(environment.view().allocated_bytes(), baseline);

		let matrix = SparseMatrix::from_triplets(
			2,
			3,
			SparseFormat::Csr,
			vec![
				(0, 0, Complex64::new(1.0, 1.0)),
				(0, 1, Complex64::new(-1.0, 0.0)),
				(0, 2, Complex64::new(0.0, 2.0)),
				(1, 0, Complex64::new(0.2, 0.0)),
			],
			SparseLimits::default(),
		)?;
		// Complete objects below are small explicit cold references for this differential.
		// The prepared execution receives only the owned partition and scalar header.
		let encoding = MatchingEncoding::from_sparse(&matrix, policy)?;

		for (targets, control_state) in [
			(vec![2, 0, 4, 1, 5], ControlState::One),
			(vec![8, 0, 4, 1, 5], ControlState::Zero),
			(vec![2, 0, 4, 1, 8], ControlState::One),
		] {
			let shard = MatchingShard::from_encoding(
				&encoding,
				quest_qsvt::CyclicPartition::new(
					usize::try_from(comm.rank())?,
					usize::try_from(comm.size())?,
				)?,
				policy,
			)?;
			let mut builder = QuantumRegionBuilder::new(9, 0)?;
			let mapped = targets
				.iter()
				.map(|&position| builder.qubit(position))
				.collect::<quest_compile::Result<Vec<_>>>()?;
			builder.oracle(
				&encoding.replay_oracle(policy)?,
				&mapped,
				&[Control::new(builder.qubit(6)?, control_state)],
			)?;
			let unitary = materialize_program(&builder.finish()?.bind(&[])?, policy)?;

			reject_malformed(&environment, &comm, &shard, &targets, policy)?;
			let before_rejection = environment.view().allocated_bytes();
			let wide =
				environment.prepare_matching(shard.clone(), QubitCount::new(16)?, targets.clone());
			// Every rank admits owned scratch before publishing the descriptor.
			// This width exceeds the unchanged rank budget at every tested size.
			expect_true!(wide.is_err());
			expect_eq!(environment.view().allocated_bytes(), before_rejection);
			let setup_start = std::time::Instant::now();
			let mut prepared = environment.prepare_matching(shard, QubitCount::new(9)?, targets)?;
			if comm.rank() == 0 {
				eprintln!(
					"matching setup_seconds={}",
					setup_start.elapsed().as_secs_f64()
				);
			}
			let outer_value = if control_state == ControlState::One {
				1 << 6
			} else {
				0
			};
			exercise(&environment, &comm, &mut prepared, &unitary, outer_value)?;
		}
	}
	Ok(())
}

/// Node placement is set once on the builder, so each node budget gets its own
/// launch: zero rejects preparation; a budget measured by a probe launch admits
/// preparation exactly and then rejects execution once a live input adds to the peak.
#[gtest]
fn node_placement_bounds_matching_preparation_and_live_peaks() -> googletest::Result<()> {
	const NAME: &str = "node_placement_bounds_matching_preparation_and_live_peaks";
	if std::env::var("QUEST_MATCHING_NODE").is_err() {
		let witnesses = quest_test_support::witness::WitnessDirectory::new()?;
		for phase in ["zero", "probe", "bounded"] {
			let status =
				quest_test_support::mpi::MpiTest::new(2, std::time::Duration::from_secs(60))?
					.args(["--exact", NAME, "--nocapture", "--test-threads=1"])
					.env("QUEST_MATCHING_NODE", phase)
					.env("QUEST_MATCHING_NODE_WITNESSES", witnesses.path())
					.status()?;
			expect_true!(status.success());
		}
		return Ok(());
	}
	let phase = std::env::var("QUEST_MATCHING_NODE")?;
	let directory = std::path::PathBuf::from(
		std::env::var_os("QUEST_MATCHING_NODE_WITNESSES")
			.ok_or_else(|| std::io::Error::other("missing node witness directory"))?,
	);
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	quest_test_support::mpi::assert_rank_count(comm.size())?;
	let parts = usize::try_from(comm.size())?;
	let node_budget = match phase.as_str() {
		"zero" => 0,
		"bounded" => std::fs::read_to_string(directory.join("maximum"))?
			.trim()
			.parse::<usize>()?
			.checked_mul(parts)
			.ok_or(quest::Error::Overflow)?,
		_ => usize::MAX,
	};
	let environment = CollectiveEnvironment::builder(&comm)
		.node_placement(NodePlacement {
			ranks_per_node: parts,
			node_budget: MemoryBudget::new(node_budget),
		})
		.build()?;
	let policy = NumericalPolicy::default();
	let matrix = SparseMatrix::from_triplets(
		2,
		3,
		SparseFormat::Csr,
		vec![
			(0, 0, Complex64::new(1.0, 1.0)),
			(0, 1, Complex64::new(-1.0, 0.0)),
			(0, 2, Complex64::new(0.0, 2.0)),
			(1, 0, Complex64::new(0.2, 0.0)),
		],
		SparseLimits::default(),
	)?;
	let encoding = MatchingEncoding::from_sparse(&matrix, policy)?;
	let shard = MatchingShard::from_encoding(
		&encoding,
		quest_qsvt::CyclicPartition::new(usize::try_from(comm.rank())?, parts)?,
		policy,
	)?;
	let targets = vec![2, 0, 4, 1, 5];
	let before = environment.view().allocated_bytes();
	let prepared = environment.prepare_matching(shard, QubitCount::new(9)?, targets);
	if phase == "zero" {
		expect_true!(prepared.is_err());
		expect_eq!(environment.view().allocated_bytes(), before);
		return Ok(());
	}
	let mut prepared = prepared?;
	if phase == "probe" {
		let maximum = support::maximum(&comm, environment.view().allocated_bytes())?;
		if comm.rank() == 0 {
			quest_test_support::witness::write(
				&directory,
				"maximum",
				maximum.to_string().as_bytes(),
			)?;
		}
		return Ok(());
	}
	let mut input = environment.state_vector_local(QubitCount::new(9)?)?;
	input.init_zero()?;
	expect_true!(prepared.admit_apply(&input, false, 0, 0).is_err());
	expect_true!(prepared.apply(&mut input, false, 0, 0).is_err());
	expect_true!(prepared.apply_scalar(&mut input, false, 0, 0).is_err());
	let local_count = input.deployment().local_amplitudes();
	for (index, value) in input
		.read_local_amplitudes(0, local_count)?
		.iter()
		.enumerate()
	{
		let expected = if comm.rank() == 0 && index == 0 {
			Complex64::new(1.0, 0.0)
		} else {
			Complex64::new(0.0, 0.0)
		};
		expect_true!((*value).sub(expected).norm() < 1e-12);
	}
	Ok(())
}

fn report_times(
	comm: &quest::collective::MpiCommunicator<'_>,
	local_times: [f64; 2],
	statistics: quest::qsvt::matching::collective::RoutingStatistics,
) -> googletest::Result<()> {
	let mut max_times = [0.0f64; 2];
	let mut sum_sent = 0u64;
	let mut sum_received = 0u64;
	let mut max_sent = 0u64;
	let mut max_received = 0u64;
	for peer in 0..comm.size() {
		let mut packet = [0u8; 32];
		packet[..8].copy_from_slice(&local_times[0].to_le_bytes());
		packet[8..16].copy_from_slice(&local_times[1].to_le_bytes());
		packet[16..24]
			.copy_from_slice(&u64::try_from(statistics.point_to_point_sent_bytes)?.to_le_bytes());
		packet[24..].copy_from_slice(
			&u64::try_from(statistics.point_to_point_received_bytes)?.to_le_bytes(),
		);
		support::broadcast(comm, peer, &mut packet)?;
		max_times[0] = max_times[0].max(f64::from_le_bytes(packet[..8].try_into()?));
		max_times[1] = max_times[1].max(f64::from_le_bytes(packet[8..16].try_into()?));
		let sent = u64::from_le_bytes(packet[16..24].try_into()?);
		let received = u64::from_le_bytes(packet[24..].try_into()?);
		sum_sent = sum_sent.checked_add(sent).ok_or(quest::Error::Overflow)?;
		sum_received = sum_received
			.checked_add(received)
			.ok_or(quest::Error::Overflow)?;
		max_sent = max_sent.max(sent);
		max_received = max_received.max(received);
	}
	expect_eq!(sum_sent, sum_received);
	if comm.rank() == 0 {
		eprintln!(
			"matching parts={} max_scalar_pair_seconds={} max_batch_pair_seconds={} total_sent_bytes={} total_received_bytes={} max_sent_bytes={} max_received_bytes={} rank0_stats={:?}",
			comm.size(),
			max_times[0],
			max_times[1],
			sum_sent,
			sum_received,
			max_sent,
			max_received,
			statistics
		);
	}

	Ok(())
}

fn exercise(
	environment: &CollectiveEnvironment<'_, '_>,
	comm: &quest::collective::MpiCommunicator<'_>,
	prepared: &mut quest::qsvt::matching::collective::PreparedMatching<'_, '_, '_>,
	unitary: &faer::Mat<Complex64>,
	outer_value: usize,
) -> googletest::Result<()> {
	let mut register = environment.state_vector_local(QubitCount::new(9)?)?;
	let local_count = register.deployment().local_amplitudes();
	let start = register
		.deployment()
		.rank()
		.checked_mul(local_count)
		.ok_or(quest::Error::Overflow)?;
	let state: Vec<_> = (0..512)
		.map(|i| Complex64::new(f64::from(i % 13) - 6.0, f64::from(i % 7) - 3.0))
		.collect();
	let norm = state.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt();
	let state: Vec<_> = state.into_iter().map(|value| value.div(norm)).collect();
	let end = start
		.checked_add(local_count)
		.ok_or(quest::Error::Overflow)?;
	let local_state = state.get(start..end).ok_or(quest::Error::Overflow)?;
	let expected: Vec<_> = (start..end)
		.map(|row| {
			state
				.iter()
				.enumerate()
				.map(|(col, value)| unitary[(row, col)].mul(*value))
				.sum::<Complex64>()
		})
		.collect();
	register.init_zero()?;
	for (chunk, values) in local_state.chunks(8).enumerate() {
		register
			.write_local_amplitudes(chunk.checked_mul(8).ok_or(quest::Error::Overflow)?, values)?;
	}
	let bytes = environment.view().allocated_bytes();
	let flag_target = prepared
		.targets()
		.first()
		.copied()
		.ok_or(quest::Error::Overflow)?;
	let invalid_mask = if comm.rank() == 0 {
		1 << flag_target
	} else {
		1 << 6
	};
	expect_true!(
		prepared
			.apply(&mut register, false, invalid_mask, 0)
			.is_err()
	);
	let untouched = register.read_local_amplitudes(0, local_count)?;
	for (actual, expected) in untouched.iter().zip(local_state) {
		expect_true!(actual.sub(*expected).norm() < 1e-12);
	}
	let scalar_start = std::time::Instant::now();
	prepared.apply_scalar(&mut register, false, 1 << 6, outer_value)?;
	prepared.apply_scalar(&mut register, true, 1 << 6, outer_value)?;
	let scalar_time = scalar_start.elapsed();
	let batch_start = std::time::Instant::now();
	prepared.apply(&mut register, false, 1 << 6, outer_value)?;
	let forward_time = batch_start.elapsed();
	expect_gt!(prepared.last_statistics().batches, 0);
	expect_le!(
		prepared.last_statistics().batches,
		usize::try_from(comm.size())?.max(4)
	);
	let flag = 1usize << flag_target;
	let expected_candidates = if flag < local_count {
		local_count / 2
	} else if start & flag == 0 {
		local_count
	} else {
		0
	};
	expect_eq!(
		prepared.last_statistics().local_pair_candidates,
		expected_candidates
	);
	expect_le!(prepared.last_statistics().maximum_batch_pairs, 64);
	expect_le!(prepared.last_statistics().maximum_routed_amplitudes, 128);
	let actual = register.read_local_amplitudes(0, local_count)?;
	for (actual, expected) in actual.iter().zip(&expected) {
		expect_true!(actual.sub(*expected).norm() < 1e-12);
	}
	let adjoint_start = std::time::Instant::now();
	prepared.apply(&mut register, true, 1 << 6, outer_value)?;
	let batch_time = forward_time.saturating_add(adjoint_start.elapsed());
	report_times(
		comm,
		[scalar_time.as_secs_f64(), batch_time.as_secs_f64()],
		prepared.last_statistics(),
	)?;

	let actual = register.read_local_amplitudes(0, local_count)?;
	for (actual, expected) in actual.iter().zip(local_state) {
		expect_true!(actual.sub(*expected).norm() < 1e-12);
	}
	expect_eq!(environment.view().allocated_bytes(), bytes);
	Ok(())
}

fn reject_malformed(
	environment: &CollectiveEnvironment<'_, '_>,
	comm: &quest::collective::MpiCommunicator<'_>,
	shard: &MatchingShard,
	targets: &[usize],
	policy: NumericalPolicy,
) -> googletest::Result<()> {
	let mut changed = shard.records().to_vec();
	if comm.rank() == 0
		&& let Some(first) = changed.first_mut()
	{
		// Negate the phase: e^{i(φ+π)} = -e^{iφ}.
		let c = first.column();
		*first = FrozenMatchingRecord::edge(
			c.color,
			c.source,
			c.destination,
			first.theta(),
			first.phase_angle() + std::f64::consts::PI,
		)?;
	}
	if shard.partition().count() == 1 {
		expect_true!(
			MatchingShard::from_parts(
				shard.header(),
				quest_qsvt::CyclicPartition::new(0, 1)?,
				changed,
				policy
			)
			.is_err()
		);
		expect_true!(
			MatchingShard::from_parts(
				shard.header(),
				quest_qsvt::CyclicPartition::new(0, 1)?,
				vec![],
				policy
			)
			.is_err()
		);
		return Ok(());
	}
	let changed = MatchingShard::from_parts(shard.header(), shard.partition(), changed, policy)?;
	expect_true!(
		environment
			.prepare_matching(changed, QubitCount::new(9)?, targets.to_vec())
			.is_err()
	);
	let dropped = MatchingShard::from_parts(shard.header(), shard.partition(), vec![], policy)?;
	expect_true!(
		environment
			.prepare_matching(dropped, QubitCount::new(9)?, targets.to_vec())
			.is_err()
	);
	let mut mismatched_header = shard.header();
	if comm.rank() == 0 {
		mismatched_header.source_identity ^= 1;
	}
	let mismatched = MatchingShard::from_parts(
		mismatched_header,
		shard.partition(),
		shard.records().to_vec(),
		policy,
	)?;
	if comm.size() > 1 {
		expect_true!(
			environment
				.prepare_matching(mismatched, QubitCount::new(9)?, targets.to_vec())
				.is_err()
		);
	}
	let mut malformed_records = shard.records().to_vec();
	if comm.rank() == 0
		&& let Some(first) = malformed_records.first_mut()
	{
		// A completion column may route anywhere in the system, so only the
		// collective permutation check can reject this one.
		let c = first.column();
		*first = FrozenMatchingRecord::completion(c.color, c.source, 3);
	}
	let malformed =
		MatchingShard::from_parts(shard.header(), shard.partition(), malformed_records, policy)?;
	let malformed = rebind_summary(comm, &malformed, policy)?;
	expect_true!(
		environment
			.prepare_matching(malformed, QubitCount::new(9)?, targets.to_vec())
			.is_err()
	);

	Ok(())
}

fn rebind_summary(
	comm: &quest::collective::MpiCommunicator<'_>,
	shard: &MatchingShard,
	policy: NumericalPolicy,
) -> googletest::Result<MatchingShard> {
	let own = shard.coverage()?;
	let mut header = shard.header();
	header.record_count = 0;
	header.record_digest = 0;
	for peer in 0..comm.size() {
		let mut packet = [0u8; 16];
		packet[..8].copy_from_slice(&u64::try_from(own.count)?.to_le_bytes());
		packet[8..].copy_from_slice(&own.digest.to_le_bytes());
		support::broadcast(comm, peer, &mut packet)?;
		header.record_count = header
			.record_count
			.checked_add(usize::try_from(u64::from_le_bytes(
				packet[..8].try_into()?,
			))?)
			.ok_or(quest::Error::Overflow)?;
		header.record_digest = header
			.record_digest
			.wrapping_add(u64::from_le_bytes(packet[8..].try_into()?));
	}
	Ok(MatchingShard::from_parts(
		header,
		shard.partition(),
		shard.records().to_vec(),
		policy,
	)?)
}
