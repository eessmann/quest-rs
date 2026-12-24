//! Frozen matching records, matching headers, record coverage and cyclic partitions.
use googletest::prelude::*;
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::{
	CyclicPartition, FrozenMatchingRecord, MatchingHeader, MatchingShard, RecordCoverage,
};

#[gtest]
fn edge_record_round_trips_through_its_words_bit_exactly() -> googletest::Result<()> {
	let record = FrozenMatchingRecord::edge(1, 6, 3, 1.25, -2.5)?;
	let words = record.to_words()?;
	let decoded = FrozenMatchingRecord::from_words(words)?;
	verify_that!(decoded, eq(record))?;
	verify_that!(decoded.to_words()?, eq(words))?;
	Ok(())
}

#[gtest]
fn completion_record_carries_the_canonical_bits_in_hdf5_v2_order() -> googletest::Result<()> {
	let record = FrozenMatchingRecord::completion(2, 5, 7);
	verify_that!(
		record.to_words()?,
		eq([
			2,
			5,
			7,
			0.0_f64.to_bits(),
			1.0_f64.to_bits(),
			1.0_f64.to_bits(),
			0.0_f64.to_bits(),
			std::f64::consts::PI.to_bits(),
			0.0_f64.to_bits(),
			0,
		])
	)?;
	verify_that!(record.is_edge(), eq(false))?;
	verify_that!(record.theta().to_bits(), eq(std::f64::consts::PI.to_bits()))?;
	verify_that!(record.phase_angle().to_bits(), eq(0))?;
	verify_that!(record.column().destination, eq(7))?;
	verify_that!(
		FrozenMatchingRecord::from_words(record.to_words()?)?,
		eq(record)
	)?;
	Ok(())
}

#[gtest]
fn boundary_edges_and_signed_zero_phase_parts_round_trip_bit_exactly() -> googletest::Result<()> {
	for record in [
		FrozenMatchingRecord::edge(0, 0, 0, 0.0, 0.0)?,
		FrozenMatchingRecord::edge(0, 1, 2, std::f64::consts::PI, 0.75)?,
		FrozenMatchingRecord::edge(3, 2, 1, 0.5, -0.0)?,
	] {
		let words = record.to_words()?;
		verify_that!(
			FrozenMatchingRecord::from_words(words)?.to_words()?,
			eq(words)
		)?;
	}
	let negative_zero = FrozenMatchingRecord::edge(3, 2, 1, 0.5, -0.0)?;
	verify_that!(
		negative_zero.column().phase.im.to_bits(),
		eq((-0.0_f64).to_bits())
	)?;
	Ok(())
}

/// Valid edge words whose fields can be broken one invariant at a time.
fn edge_words() -> googletest::Result<[u64; 10]> {
	Ok(FrozenMatchingRecord::edge(1, 4, 3, 1.0, 0.5)?.to_words()?)
}
fn rejection(words: [u64; 10]) -> googletest::Result<String> {
	Ok(FrozenMatchingRecord::from_words(words)
		.err()
		.map(|error| error.to_string())
		.ok_or_else(|| std::io::Error::other("malformed record words decoded"))?)
}

#[gtest]
fn decoding_rejects_an_edge_tag_above_one() -> googletest::Result<()> {
	let mut words = edge_words()?;
	words[9] = 2;
	verify_that!(rejection(words)?, contains_substring("edge tag"))?;
	Ok(())
}

#[gtest]
fn decoding_and_construction_reject_a_non_finite_angle() -> googletest::Result<()> {
	for (slot, value) in [(7, f64::NAN), (8, f64::INFINITY)] {
		let mut words = edge_words()?;
		words[slot] = value.to_bits();
		verify_that!(rejection(words)?, contains_substring("non-finite"))?;
	}
	verify_that!(
		FrozenMatchingRecord::edge(0, 0, 0, f64::NAN, 0.0).is_err(),
		eq(true)
	)?;
	verify_that!(
		FrozenMatchingRecord::edge(0, 0, 0, 1.0, f64::NEG_INFINITY).is_err(),
		eq(true)
	)?;
	Ok(())
}

#[gtest]
fn decoding_and_construction_reject_theta_outside_zero_to_pi() -> googletest::Result<()> {
	for theta in [-1e-9, std::f64::consts::PI + 1e-9, 4.0] {
		let mut words = edge_words()?;
		words[7] = f64::to_bits(theta);
		verify_that!(rejection(words)?, contains_substring("outside [0, pi]"))?;
		verify_that!(
			FrozenMatchingRecord::edge(0, 0, 0, theta, 0.0).is_err(),
			eq(true)
		)?;
	}
	Ok(())
}

#[gtest]
fn decoding_rejects_a_non_unit_column() -> googletest::Result<()> {
	for (slot, scale) in [(3, 1.5), (4, 0.5), (5, 2.0), (6, f64::NAN)] {
		let mut words = edge_words()?;
		words[slot] = (f64::from_bits(words[slot]) * scale).to_bits();
		verify_that!(rejection(words)?, contains_substring("non-unit"))?;
	}
	Ok(())
}

#[gtest]
fn decoding_rejects_angles_that_disagree_with_the_column() -> googletest::Result<()> {
	// Each change keeps the column unit and the angles admissible, so only
	// the agreement between them is broken.
	for (slot, value) in [(7, 1.0 + 1e-9), (8, 0.5 - 1e-9)] {
		let mut words = edge_words()?;
		words[slot] = f64::to_bits(value);
		verify_that!(rejection(words)?, contains_substring("disagree"))?;
	}
	// Within the tolerance, the frozen column is kept bit for bit.
	let mut words = edge_words()?;
	words[7] = f64::to_bits(1.0 + 1e-14);
	verify_that!(
		FrozenMatchingRecord::from_words(words)?.to_words()?,
		eq(words)
	)?;
	Ok(())
}

#[gtest]
fn decoding_rejects_non_canonical_completion_bits() -> googletest::Result<()> {
	let canonical = FrozenMatchingRecord::completion(0, 3, 1).to_words()?;
	// A completion column must carry exactly the canonical bits, even where an
	// alternative would still be a unit column that agrees with its angles.
	for (slot, value) in [
		(3, f64::to_bits(-0.0)),
		(6, f64::to_bits(-0.0)),
		(7, f64::to_bits(0.0)),
		(8, f64::to_bits(-0.0)),
		(5, f64::to_bits(-1.0)),
	] {
		let mut words = canonical;
		words[slot] = value;
		verify_that!(
			rejection(words)?,
			contains_substring("noncanonical completion")
		)?;
	}
	Ok(())
}

const fn header() -> MatchingHeader {
	MatchingHeader {
		rows: 3,
		cols: 4,
		system_qubits: 2,
		color_qubits: 1,
		num_colors: 2,
		beta: 0.5,
		alpha: 1.0,
		source_identity: 0xabc,
		record_count: 9,
		record_digest: 0x1234,
	}
}

#[gtest]
fn header_round_trips_through_its_words_in_hdf5_v2_order() -> googletest::Result<()> {
	let words = header().to_words()?;
	verify_that!(
		words,
		eq([
			3,
			4,
			2,
			1,
			2,
			0.5_f64.to_bits(),
			1.0_f64.to_bits(),
			0xabc,
			9,
			0x1234,
		])
	)?;
	verify_that!(MatchingHeader::from_words(words)?, eq(header()))?;
	Ok(())
}

#[gtest]
fn header_decoding_rejects_a_header_that_does_not_validate() -> googletest::Result<()> {
	let valid = header().to_words()?;
	for (slot, value) in [
		(0, 0),                  // no rows
		(1, 5),                  // more cols than the system holds
		(3, 2),                  // colour width disagrees with the colour count
		(5, f64::NAN.to_bits()), // non-finite beta
		(6, 2.0_f64.to_bits()),  // alpha is not beta times the colour count
		(2, 64),                 // system width overflows
	] {
		let mut words = valid;
		words[slot] = value;
		verify_that!(MatchingHeader::from_words(words).is_err(), eq(true))?;
	}
	Ok(())
}

#[gtest]
fn domain_check_rejects_indices_outside_the_header() -> googletest::Result<()> {
	// The header has 3 rows, 4 cols, a 4-dimensional system and 2 colours.
	let header = header();
	verify_that!(
		FrozenMatchingRecord::edge(1, 3, 2, 1.0, 0.0)?
			.check_domain(header)
			.is_ok(),
		eq(true)
	)?;
	// A completion column may route the padded row outside rows × cols.
	verify_that!(
		FrozenMatchingRecord::completion(1, 3, 3)
			.check_domain(header)
			.is_ok(),
		eq(true)
	)?;
	for record in [
		FrozenMatchingRecord::completion(2, 0, 0), // colour out of range
		FrozenMatchingRecord::completion(0, 4, 0), // source out of range
		FrozenMatchingRecord::completion(0, 0, 4), // destination out of range
		FrozenMatchingRecord::edge(0, 0, 3, 1.0, 0.0)?, // edge row outside rows
	] {
		verify_that!(record.check_domain(header).is_err(), eq(true))?;
	}
	let wider = MatchingHeader {
		cols: 3,
		rows: 4,
		..header
	};
	verify_that!(
		FrozenMatchingRecord::edge(0, 3, 0, 1.0, 0.0)?
			.check_domain(wider)
			.is_err(),
		eq(true)
	)?;
	Ok(())
}

fn coverage<'a>(
	records: impl IntoIterator<Item = &'a FrozenMatchingRecord>,
) -> quest_qsvt::Result<RecordCoverage> {
	let mut coverage = RecordCoverage::default();
	for record in records {
		coverage.add(record)?;
	}
	Ok(coverage)
}

#[gtest]
fn coverage_digest_still_covers_only_the_seven_column_words() -> googletest::Result<()> {
	let records = [
		FrozenMatchingRecord::edge(0, 0, 1, 1.25, -2.5)?,
		FrozenMatchingRecord::edge(1, 2, 0, std::f64::consts::PI, 0.0)?,
		FrozenMatchingRecord::completion(0, 1, 0),
		FrozenMatchingRecord::completion(1, 3, 3),
	];
	// Computed by the column digest that v2 headers were written with.
	// (googletest's `verify_that!` would call `RecordCoverage::check` on the subject.)
	let RecordCoverage { count, digest } = coverage(&records)?;
	verify_that!((count, digest), eq((4, 8_343_410_040_296_260_724)))?;
	Ok(())
}

fn quarter_turns(n: usize, phase: f64) -> quest_qsvt::Result<Vec<FrozenMatchingRecord>> {
	(0..n)
		.map(|source| FrozenMatchingRecord::edge(0, source, source ^ 1, 0.0, phase))
		.collect()
}
fn header_for(n: usize, coverage: RecordCoverage) -> MatchingHeader {
	MatchingHeader {
		rows: n,
		cols: n,
		system_qubits: usize::try_from(n.trailing_zeros()).unwrap_or(usize::MAX),
		color_qubits: 0,
		num_colors: 1,
		beta: 1.0,
		alpha: 1.0,
		source_identity: 42,
		record_count: coverage.count,
		record_digest: coverage.digest,
	}
}

#[gtest]
fn coverage_check_rejects_opposite_phases_instead_of_cancelling_them() -> googletest::Result<()> {
	let quarter = std::f64::consts::FRAC_PI_2;
	for n in [4_usize, 8, 32] {
		let original = coverage(&quarter_turns(n, quarter)?)?;
		let header = header_for(n, original);
		verify_that!(original.check(header).is_ok(), eq(true))?;
		let opposite = coverage(&quarter_turns(n, -quarter)?)?;
		verify_that!(opposite.count, eq(original.count))?;
		verify_that!(opposite.check(header).is_err(), eq(true))?;
	}
	let fewer = coverage(&quarter_turns(3, quarter)?)?;
	verify_that!(
		fewer
			.check(header_for(4, coverage(&quarter_turns(4, quarter)?)?))
			.is_err(),
		eq(true)
	)?;
	Ok(())
}

#[gtest]
fn coverage_digest_counts_a_signed_zero_phase_part() -> googletest::Result<()> {
	let positive = coverage(&quarter_turns(8, 0.0)?)?;
	let negative = coverage(&quarter_turns(8, -0.0)?)?;
	verify_that!(negative.digest, not(eq(positive.digest)))?;
	Ok(())
}

#[gtest]
fn cyclic_partition_requires_a_power_of_two_count_and_an_index_below_it() -> googletest::Result<()>
{
	for (index, count) in [(0, 0), (0, 3), (1, 6), (2, 2), (4, 4)] {
		verify_that!(CyclicPartition::new(index, count).is_err(), eq(true))?;
	}
	let part = CyclicPartition::new(1, 4)?;
	verify_that!((part.index(), part.count()), eq((1, 4)))?;
	Ok(())
}

#[gtest]
fn cyclic_partition_owns_sources_congruent_to_its_index() -> googletest::Result<()> {
	let part = CyclicPartition::new(3, 4)?;
	let owned: Vec<_> = (0..12).filter(|&source| part.owns(source)).collect();
	verify_that!(owned, eq(&[3, 7, 11]))?;
	verify_that!(part.owner(10), eq(2))?;
	let whole = CyclicPartition::new(0, 1)?;
	verify_that!((0..5).all(|source| whole.owns(source)), eq(true))?;
	Ok(())
}

#[gtest]
fn a_finer_partition_refines_a_part_only_when_all_its_sources_belong_to_it()
-> googletest::Result<()> {
	let rank = CyclicPartition::new(1, 2)?;
	verify_that!(CyclicPartition::new(1, 2)?.refines(rank), eq(true))?;
	verify_that!(CyclicPartition::new(3, 8)?.refines(rank), eq(true))?;
	verify_that!(CyclicPartition::new(2, 8)?.refines(rank), eq(false))?;
	// A coarser partition never refines a finer one.
	verify_that!(CyclicPartition::new(1, 1).is_err(), eq(true))?;
	verify_that!(CyclicPartition::new(0, 1)?.refines(rank), eq(false))?;
	Ok(())
}

#[gtest]
fn combined_coverage_does_not_depend_on_order_or_partition() -> googletest::Result<()> {
	let mut records = quarter_turns(32, std::f64::consts::FRAC_PI_2)?;
	let whole = coverage(&records)?;
	records.reverse();
	let reversed = coverage(&records)?;
	verify_that!(
		(reversed.count, reversed.digest),
		eq((whole.count, whole.digest))
	)?;
	for parts in [1, 2, 4, 8] {
		let mut combined = RecordCoverage::default();
		for index in (0..parts).rev() {
			let part = CyclicPartition::new(index, parts)?;
			let own = coverage(records.iter().filter(|r| part.owns(r.column().source)))?;
			combined = combined.combine(own)?;
		}
		verify_that!(
			(combined.count, combined.digest),
			eq((whole.count, whole.digest))
		)?;
	}
	Ok(())
}

#[gtest]
fn shard_admits_only_records_its_partition_owns() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let records = quarter_turns(8, std::f64::consts::FRAC_PI_2)?;
	let header = header_for(8, coverage(&records)?);
	let odd = CyclicPartition::new(1, 2)?;
	verify_that!(
		MatchingShard::from_parts(header, odd, records.clone(), policy).is_err(),
		eq(true)
	)?;
	let owned: Vec<_> = records
		.iter()
		.copied()
		.filter(|r| odd.owns(r.column().source))
		.collect();
	let shard = MatchingShard::from_parts(header, odd, owned, policy)?;
	verify_that!(shard.partition(), eq(odd))?;
	verify_that!(shard.records().len(), eq(4))?;
	verify_that!(shard.record(0, 3)?.column().destination, eq(2))?;
	verify_that!(shard.record(0, 2).is_err(), eq(true))?;
	Ok(())
}

#[gtest]
fn shard_returns_the_completion_column_for_an_untouched_source() -> googletest::Result<()> {
	let records = quarter_turns(2, 0.0)?;
	let header = MatchingHeader {
		rows: 2,
		cols: 2,
		system_qubits: 2,
		..header_for(2, coverage(&records)?)
	};
	let shard = MatchingShard::from_parts(
		header,
		CyclicPartition::new(0, 1)?,
		records,
		NumericalPolicy::default(),
	)?;
	verify_that!(
		shard.record(0, 3)?,
		eq(FrozenMatchingRecord::completion(0, 3, 3))
	)?;
	verify_that!(shard.record(0, 4).is_err(), eq(true))?;
	Ok(())
}

#[gtest]
fn shard_admission_rejects_duplicates_and_records_outside_the_header() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let whole = CyclicPartition::new(0, 1)?;
	let records = quarter_turns(8, std::f64::consts::FRAC_PI_2)?;
	let header = header_for(8, coverage(&records)?);
	let mut duplicated = records.clone();
	duplicated.push(records[0]);
	verify_that!(
		MatchingShard::from_parts(header, whole, duplicated, policy).is_err(),
		eq(true)
	)?;
	let mut foreign = records.clone();
	foreign[0] = FrozenMatchingRecord::completion(1, 0, 0);
	verify_that!(
		MatchingShard::from_parts(header, whole, foreign, policy).is_err(),
		eq(true)
	)?;
	verify_that!(
		MatchingShard::from_parts(header, whole, records, policy).is_ok(),
		eq(true)
	)?;
	Ok(())
}

#[gtest]
fn single_rank_shard_admission_checks_coverage_against_the_header() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let whole = CyclicPartition::new(0, 1)?;
	let quarter = std::f64::consts::FRAC_PI_2;
	let records = quarter_turns(8, quarter)?;
	let header = header_for(8, coverage(&records)?);
	verify_that!(
		MatchingShard::from_parts(header, whole, quarter_turns(8, -quarter)?, policy).is_err(),
		eq(true)
	)?;
	verify_that!(
		MatchingShard::from_parts(header, whole, records[1..].to_vec(), policy).is_err(),
		eq(true)
	)?;
	// With several ranks, each part holds only some of the records; the
	// collective coverage reduction, not the shard, compares them to the header.
	let even = CyclicPartition::new(0, 2)?;
	let part: Vec<_> = records
		.iter()
		.copied()
		.filter(|r| even.owns(r.column().source))
		.collect();
	verify_that!(
		MatchingShard::from_parts(header, even, part, policy).is_ok(),
		eq(true)
	)?;
	Ok(())
}
