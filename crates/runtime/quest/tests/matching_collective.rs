//! The collective matching's fused apply and its scalar verifier, each against the
//! encoding's own reference, and what its preparation refuses.
#![cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
use googletest::prelude::*;
use quest::collective::{CollectiveEnvironment, MpiCommunicator, MpiRuntime, NodePlacement};
#[path = "../examples/support/mpi.rs"]
mod coordination;
#[path = "support/prepared_source.rs"]
mod prepared_source;
use prepared_source::Layout;
use quest::qsvt::matching::collective::PreparedMatching;
use quest::qsvt::source_transform::{Controls, ExecutionLimits, PreparedSource};
use quest::{MemoryBudget, QubitCount};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::{FrozenMatchingRecord, MatchingEncoding, MatchingShard};

#[path = "matching_collective/buffer_reuse.rs"]
mod buffer_reuse;

#[gtest]
fn matching_shards_route_all_sectors_without_global_storage() -> Result<()> {
	prepared_source::on_ranks(
		"matching_shards_route_all_sectors_without_global_storage",
		&[1, 2, 4, 8],
		route_all_sectors,
	)
}
#[gtest]
fn matching_shards_route_all_sectors_on_a_split_communicator() -> Result<()> {
	prepared_source::on_ranks(
		"matching_shards_route_all_sectors_on_a_split_communicator",
		&[4],
		|world| route_all_sectors(&world.split_power_of_two(2)?),
	)
}
fn route_all_sectors(comm: &MpiCommunicator<'_>) -> Result<()> {
	let environment = CollectiveEnvironment::builder(comm)
		.memory_budget(MemoryBudget::new(128 * 1024))
		.build()?;
	registers_are_partitioned(&environment)?;
	reject_balanced_sign_flip(&environment)?;
	// The complete encoding is a small explicit reference; the prepared execution
	// receives only this rank's partition and the scalar header.
	let encoding = prepared_source::matching(0, 1.)?;
	let (rank, ranks) = (usize::try_from(comm.rank())?, usize::try_from(comm.size())?);
	for targets in [
		vec![2, 0, 4, 1, 5],
		vec![8, 0, 4, 1, 5],
		vec![2, 0, 4, 1, 8],
	] {
		let shard = prepared_source::shard(&encoding, rank, ranks)?;
		reject_malformed(
			&environment,
			comm,
			&shard,
			&targets,
			NumericalPolicy::default(),
		)?;
		// This width exceeds the rank budget at every tested size, and its scratch is
		// admitted before it is allocated.
		let before = environment.view().allocated_bytes();
		let wide = environment.prepare_matching(
			shard.clone(),
			QubitCount::new(16)?,
			targets.clone(),
			ExecutionLimits::default(),
		);
		expect_true!(wide.is_err());
		expect_eq!(environment.view().allocated_bytes(), before);
		let layout = Layout {
			targets,
			selectors: vec![],
			..prepared_source::weighted_layout()?
		};
		let mut prepared = environment.prepare_matching(
			shard,
			layout.count,
			layout.targets.clone(),
			ExecutionLimits::default(),
		)?;
		exercise(&environment, &mut prepared, &encoding, &layout)?;
	}
	Ok(())
}
fn registers_are_partitioned(environment: &CollectiveEnvironment<'_, '_>) -> Result<()> {
	let ranks = usize::try_from(environment.communicator().size())?;
	let sampled = environment.state_vector_local(QubitCount::new(4)?)?;
	expect_eq!(sampled.deployment().is_distributed(), ranks > 1);
	expect_eq!(
		sampled.deployment().host_array_bytes(),
		sampled
			.deployment()
			.local_amplitudes()
			.checked_mul(if ranks > 1 { 32 } else { 16 })
			.ok_or(quest::Error::Overflow)?
	);
	expect_eq!(sampled.deployment().device_array_bytes(), 0);
	drop(sampled);
	if ranks > 1 {
		expect_true!(environment.state_vector(QubitCount::new(12)?).is_err());
		let partitioned = environment.state_vector_local(QubitCount::new(12)?)?;
		expect_eq!(
			partitioned.deployment().local_amplitudes(),
			4096_usize
				.checked_div(ranks)
				.ok_or(quest::Error::Overflow)?
		);
	}
	Ok(())
}
/// A balanced sign flip once canceled in an additive digest. It is rejected before any
/// native state changes, on split lanes too.
fn reject_balanced_sign_flip(environment: &CollectiveEnvironment<'_, '_>) -> Result<()> {
	let policy = NumericalPolicy::default();
	let comm = environment.communicator();
	let quarter = std::f64::consts::FRAC_PI_2;
	let positive = (0..4)
		.map(|source| FrozenMatchingRecord::edge(0, source, source ^ 1, 0.0, quarter))
		.collect::<quest_qsvt::Result<Vec<_>>>()?;
	let mut summary = quest_qsvt::matching::RecordCoverage::default();
	for record in &positive {
		summary.add(record)?;
	}
	let header = quest_qsvt::matching::MatchingHeader {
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
	let part = quest_qsvt::matching::CyclicPartition::new(rank, parts)?;
	let changed = positive
		.into_iter()
		.map(|r| r.column())
		.filter(|c| part.owns(c.source))
		.map(|c| FrozenMatchingRecord::edge(0, c.source, c.destination, 0.0, -quarter))
		.collect::<quest_qsvt::Result<Vec<_>>>()?;
	let baseline = environment.view().allocated_bytes();
	let changed = MatchingShard::from_parts(
		header,
		quest_qsvt::matching::CyclicPartition::new(rank, parts)?,
		changed,
		policy,
	);
	if parts == 1 {
		expect_true!(changed.is_err());
	} else {
		expect_true!(
			environment
				.prepare_matching(
					changed?,
					QubitCount::new(5)?,
					vec![0, 1, 2],
					ExecutionLimits::default()
				)
				.is_err()
		);
	}
	expect_eq!(environment.view().allocated_bytes(), baseline);
	Ok(())
}

/// Node placement is set once on the builder, so each node budget gets its own
/// launch: zero rejects preparation; a budget measured by a probe launch admits
/// preparation exactly and then rejects execution once a live input adds to the peak.
#[gtest]
fn node_placement_bounds_matching_preparation_and_live_peaks() -> Result<()> {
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
	let shard = prepared_source::shard(
		&prepared_source::matching(0, 1.)?,
		usize::try_from(comm.rank())?,
		parts,
	)?;
	let targets = vec![2, 0, 4, 1, 5];
	let before = environment.view().allocated_bytes();
	let prepared = environment.prepare_matching(
		shard,
		QubitCount::new(9)?,
		targets,
		ExecutionLimits::default(),
	);
	if phase == "zero" {
		expect_true!(prepared.is_err());
		expect_eq!(environment.view().allocated_bytes(), before);
		return Ok(());
	}
	let mut prepared = prepared?;
	if phase == "probe" {
		let maximum = coordination::maximum(&comm, environment.view().allocated_bytes())?;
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
	let bytes = || environment.view().allocated_bytes();
	prepared_source::rejection(&mut input, bytes, |input| {
		prepared.admit(input, false, Controls::NONE)
	})?;
	prepared_source::rejection(&mut input, bytes, |input| {
		prepared.apply(input, false, Controls::NONE)
	})?;
	prepared_source::rejection(&mut input, bytes, |input| {
		prepared.apply_scalar(input, false, Controls::NONE)
	})?;
	Ok(())
}

fn exercise<'comm, 'runtime>(
	environment: &CollectiveEnvironment<'comm, 'runtime>,
	prepared: &mut PreparedMatching<'_, 'comm, 'runtime>,
	encoding: &MatchingEncoding,
	layout: &Layout,
) -> Result<()> {
	use prepared_source::Amplitudes as _;
	let mut register = environment.state_vector_local(layout.count)?;
	register.load(&prepared_source::state(layout.count))?;
	let bytes = || environment.view().allocated_bytes();
	let comm = environment.communicator();
	let ranks = usize::try_from(comm.size())?;
	let flag = 1_usize << layout.targets.first().or_fail()?;
	let outer = 1 << layout.outer;
	let mismatched = Controls::new(if comm.rank() == 0 { flag } else { outer }, 0)?;
	prepared_source::rejection(&mut register, bytes, |register| {
		prepared.apply(register, false, mismatched)
	})?;
	prepared_source::rejection(&mut register, bytes, |register| {
		prepared.apply_scalar(register, false, mismatched)
	})?;
	let reference = |block: &mut [quest::Complex64], adjoint| {
		encoding.apply_reference(block, adjoint, NumericalPolicy::default())
	};
	let whole = (layout.count, layout.targets.as_slice(), layout.controls()?);
	prepared_source::differential(
		&mut register,
		whole,
		reference,
		bytes,
		|register, adjoint, controls| prepared.apply_scalar(register, adjoint, controls),
		|()| Ok(()),
	)?;
	let range = register.range();
	let candidates = if flag < range.len() {
		range.len() / 2
	} else if range.start & flag == 0 {
		range.len()
	} else {
		0
	};
	prepared_source::differential(
		&mut register,
		whole,
		reference,
		bytes,
		|register, adjoint, controls| prepared.apply(register, adjoint, controls),
		|applied| {
			let routing = applied.telemetry.routing;
			verify_that!(routing.batches, all!(gt(0), le(ranks.max(4))))?;
			verify_that!(routing.local_pair_candidates, eq(candidates))?;
			verify_that!(routing.maximum_batch_pairs, le(64))?;
			verify_that!(routing.maximum_routed_amplitudes, le(128))?;
			let sent = u64::try_from(routing.point_to_point_sent_bytes)?;
			let received = u64::try_from(routing.point_to_point_received_bytes)?;
			let total = |values: Vec<u64>| values.iter().sum::<u64>();
			verify_that!(
				total(coordination::gather(comm, sent)?),
				eq(total(coordination::gather(comm, received)?))
			)
		},
	)
}

fn reject_malformed(
	environment: &CollectiveEnvironment<'_, '_>,
	comm: &quest::collective::MpiCommunicator<'_>,
	shard: &MatchingShard,
	targets: &[usize],
	policy: NumericalPolicy,
) -> Result<()> {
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
				quest_qsvt::matching::CyclicPartition::new(0, 1)?,
				changed,
				policy
			)
			.is_err()
		);
		expect_true!(
			MatchingShard::from_parts(
				shard.header(),
				quest_qsvt::matching::CyclicPartition::new(0, 1)?,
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
			.prepare_matching(
				changed,
				QubitCount::new(9)?,
				targets.to_vec(),
				ExecutionLimits::default()
			)
			.is_err()
	);
	let dropped = MatchingShard::from_parts(shard.header(), shard.partition(), vec![], policy)?;
	expect_true!(
		environment
			.prepare_matching(
				dropped,
				QubitCount::new(9)?,
				targets.to_vec(),
				ExecutionLimits::default()
			)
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
				.prepare_matching(
					mismatched,
					QubitCount::new(9)?,
					targets.to_vec(),
					ExecutionLimits::default()
				)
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
			.prepare_matching(
				malformed,
				QubitCount::new(9)?,
				targets.to_vec(),
				ExecutionLimits::default()
			)
			.is_err()
	);

	Ok(())
}

fn rebind_summary(
	comm: &quest::collective::MpiCommunicator<'_>,
	shard: &MatchingShard,
	policy: NumericalPolicy,
) -> Result<MatchingShard> {
	let own = shard.coverage()?;
	let mut header = shard.header();
	header.record_count = 0;
	header.record_digest = 0;
	for peer in 0..comm.size() {
		let mut packet = [0u8; 16];
		packet[..8].copy_from_slice(&u64::try_from(own.count)?.to_le_bytes());
		packet[8..].copy_from_slice(&own.digest.to_le_bytes());
		coordination::broadcast(comm, peer, &mut packet)?;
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
