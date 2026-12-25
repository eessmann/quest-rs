//! Test-only real excess capacities, each isolated in a fresh subprocess.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
static FILL: AtomicUsize = AtomicUsize::new(0);
pub(super) fn fill() {
	FILL.fetch_add(1, Ordering::Relaxed);
}
pub(super) fn inflate<T>(values: &mut Vec<T>, stage: &str) -> Result<()> {
	if std::env::var("QUEST_IO_CAPACITY_CHILD").as_deref() == Ok(stage) {
		values
			.try_reserve_exact(match stage {
				"receipts" => 512,
				"typed" | "disk" => 1024,
				_ => 32768,
			})
			.map_err(|_| Error::Budget("test capacity reserve"))?;
	}
	Ok(())
}
/// Descriptors open on the temporary bucket while each row is written; at most
/// one is expected. Zero means no row has been observed yet.
static WRITE_DESCRIPTORS: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "linux")]
pub(super) fn written(temporary: &Path) -> Result<()> {
	use std::os::unix::fs::MetadataExt;
	let metadata = std::fs::metadata(temporary)?;
	let descriptors = std::fs::read_dir("/proc/self/fd")?
		.filter_map(std::result::Result::ok)
		.filter_map(|entry| std::fs::metadata(entry.path()).ok())
		.filter(|target| target.dev() == metadata.dev() && target.ino() == metadata.ino())
		.count();
	WRITE_DESCRIPTORS.fetch_max(descriptors, Ordering::Relaxed);
	Ok(())
}
#[cfg(not(target_os = "linux"))]
pub(super) const fn written(_: &Path) -> Result<()> {
	Ok(())
}
pub(super) fn inflate_string(text: &mut String) -> Result<()> {
	if std::env::var("QUEST_IO_CAPACITY_CHILD").as_deref() == Ok("string") {
		text.try_reserve_exact(32768)
			.map_err(|_| Error::Budget("test string capacity"))?;
	}
	Ok(())
}
#[test]
#[allow(
	clippy::panic_in_result_fn,
	reason = "Bounded subprocesses prove real-capacity rejection before Rust fill/conversion"
)]
fn read_capacity_admission_precedes_fill() -> std::result::Result<(), Box<dyn std::error::Error>> {
	if std::env::var("QUEST_IO_CAPACITY_CHILD").is_err() {
		for mode in ["manifest-input", "receipts", "string", "typed", "disk"] {
			let output = std::process::Command::new(std::env::current_exe()?)
				.args([
					"--exact",
					"sharded_matching::capacity_tests::read_capacity_admission_precedes_fill",
					"--nocapture",
					"--test-threads=1",
				])
				.env("QUEST_IO_CAPACITY_CHILD", mode)
				.output()?;
			assert!(
				output.status.success(),
				"{mode}: {} {}",
				String::from_utf8_lossy(&output.stdout),
				String::from_utf8_lossy(&output.stderr)
			);
		}
		return Ok(());
	}
	let directory = tempfile::tempdir()?;
	let path = directory.path().join("manifest.json");
	let limits = ShardIoLimits {
		chunk_records: 2,
		max_buffer_bytes: 32768,
		max_manifest_bytes: 32768,
		max_buckets: 1,
		max_records: 2,
		max_file_bytes: 1_048_576,
	};
	let shard = identity_shard()?;
	let header = shard.header();
	let receipt = write_bucket(directory.path(), &shard, whole()?, limits)?;
	MatchingManifest::new(header, vec![receipt], limits)?.publish(&path, limits)?;
	let mode = std::env::var("QUEST_IO_CAPACITY_CHILD")?;
	if ["manifest-input", "receipts", "string"].contains(&mode.as_str()) {
		assert!(MatchingManifest::open(&path, limits).is_err());
		assert_eq!(
			FILL.load(Ordering::Relaxed),
			match mode.as_str() {
				"receipts" => 2,
				"string" => 1,
				_ => 0,
			}
		);
	} else if mode == "disk" {
		// The integrity pass reads raw rows, so an excess disk buffer rejects there.
		let manifest = MatchingManifest::open(&path, limits)?;
		FILL.store(0, Ordering::Relaxed);
		assert!(manifest.open_bucket(directory.path(), 0, limits).is_err());
		assert_eq!(FILL.load(Ordering::Relaxed), 0);
	} else {
		// Only the read pass decodes, so an excess typed buffer rejects there.
		let manifest = MatchingManifest::open(&path, limits)?;
		let input = manifest.open_bucket(directory.path(), 0, limits)?;
		FILL.store(0, Ordering::Relaxed);
		assert!(input.visit_records(false, |_| Ok(())).is_err());
		assert_eq!(FILL.load(Ordering::Relaxed), 0);
	}
	Ok(())
}

fn whole() -> Result<CyclicPartition> {
	Ok(CyclicPartition::new(0, 1)?)
}
/// The two identity columns of a 2 × 2 identity, both owned by one part.
fn identity_shard() -> Result<MatchingShard> {
	let records = vec![
		FrozenMatchingRecord::edge(0, 0, 0, 0.0, 0.0)?,
		FrozenMatchingRecord::edge(0, 1, 1, 0.0, 0.0)?,
	];
	let mut coverage = quest_qsvt::matching::RecordCoverage::default();
	for record in &records {
		coverage.add(record)?;
	}
	let header = MatchingHeader {
		rows: 2,
		cols: 2,
		system_qubits: 1,
		color_qubits: 0,
		num_colors: 1,
		beta: 1.,
		alpha: 1.,
		source_identity: 17,
		record_count: coverage.count,
		record_digest: coverage.digest,
	};
	Ok(MatchingShard::from_parts(
		header,
		whole()?,
		records,
		quest_qsvt::NumericalPolicy::default(),
	)?)
}

#[test]
#[allow(
	clippy::panic_in_result_fn,
	reason = "The rejected row must surface the record decoder's own error"
)]
fn read_rejects_a_malformed_row_with_the_record_decode_error()
-> std::result::Result<(), Box<dyn std::error::Error>> {
	let directory = tempfile::tempdir()?;
	let limits = ShardIoLimits::default();
	let shard = identity_shard()?;
	let header = shard.header();
	// Valid receipts over one row whose edge tag no record can carry.
	let mut rows = Vec::new();
	for record in shard.records() {
		rows.push(DiskRecord::from_words(record.to_words()?));
	}
	if let Some(last) = rows.last_mut() {
		last.is_edge = 2;
	}
	let receipt = write_rows(
		directory.path(),
		header,
		whole()?,
		rows.into_iter().map(Ok),
		limits,
	)?;
	let manifest = MatchingManifest::new(header, vec![receipt], limits)?;
	let input = manifest.open_bucket(directory.path(), 0, limits)?;
	let error = input
		.visit_records(false, |_| Ok(()))
		.err()
		.ok_or("malformed row was read")?;
	assert!(
		matches!(error, Error::Model(quest_qsvt::Error::Encoding(message)) if message.contains("edge tag")),
		"{error}"
	);
	Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[allow(
	clippy::panic_in_result_fn,
	reason = "Descriptor counts are observed on the writer's own rows"
)]
fn shard_writer_has_no_extra_descriptor_during_hdf5_writes()
-> std::result::Result<(), Box<dyn std::error::Error>> {
	let directory = tempfile::tempdir()?;
	WRITE_DESCRIPTORS.store(0, Ordering::Relaxed);
	write_bucket(
		directory.path(),
		&identity_shard()?,
		whole()?,
		ShardIoLimits::default(),
	)?;
	// A second descriptor retained by the path guard would still be open when
	// that guard unlinks a rejected bucket, causing an NFS silly-rename.
	assert_eq!(WRITE_DESCRIPTORS.load(Ordering::Relaxed), 1);
	Ok(())
}
