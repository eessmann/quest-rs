//! The matching gate stream and its admission, over whole-shard directories.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "Small explicit permutations and bounded whole-register references"
)]
mod portfolio_support;
use googletest::prelude::*;
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsvt::matching::{
	CyclicPartition, FrozenMatchingRecord, MatchingEncoding, MatchingHeader, MatchingShard,
	RecordCoverage,
};
use quest_qsvt::matching_directory::{
	MatchingDirectory, OrderedRecord, ReplayLimits, ShardDirectory,
};
use quest_qsvt::replay::{EncodingDescriptor, ReplayEncoding, ReplayGate, ReplayKind};
use quest_qsvt::{Complex64, Error, NumericalPolicy};

/// One listed column: its source, its destination and, for an edge, θ and φ.
type Column = (usize, usize, Option<(f64, f64)>);

fn real(count: usize) -> quest_qsvt::Result<f64> {
	u32::try_from(count)
		.map(f64::from)
		.map_err(|_| Error::Budget("fixture count"))
}
fn shard(
	system_qubits: usize,
	colors: &[&[Column]],
	partition: CyclicPartition,
) -> quest_qsvt::Result<MatchingShard> {
	let mut records = Vec::new();
	let mut coverage = RecordCoverage::default();
	for (color, columns) in colors.iter().enumerate() {
		for &(source, destination, edge) in *columns {
			let record = match edge {
				Some((theta, phase)) => {
					FrozenMatchingRecord::edge(color, source, destination, theta, phase)?
				}
				None => FrozenMatchingRecord::completion(color, source, destination),
			};
			coverage.add(&record)?;
			records.push(record);
		}
	}
	let num_colors = colors.len().next_power_of_two();
	let color_qubits = usize::try_from(num_colors.ilog2()).map_err(|_| Error::Budget("colors"))?;
	let header = MatchingHeader {
		rows: 1 << system_qubits,
		cols: 1 << system_qubits,
		system_qubits,
		color_qubits,
		num_colors,
		beta: 1.0,
		alpha: real(num_colors)?,
		source_identity: 7,
		record_count: coverage.count,
		record_digest: coverage.digest,
	};
	MatchingShard::from_parts(header, partition, records, NumericalPolicy::default())
}
fn whole(system_qubits: usize, colors: &[&[Column]]) -> quest_qsvt::Result<MatchingShard> {
	shard(system_qubits, colors, CyclicPartition::new(0, 1)?)
}
/// Every (colour, source) the directory marks as leading its cycle.
fn leaders(directory: &impl MatchingDirectory) -> quest_qsvt::Result<Vec<(usize, usize)>> {
	let mut leaders = Vec::new();
	for color in 0..directory.header().num_colors {
		let mut bound = None;
		while let Some(ordered) = directory.next_record(color, bound, false)? {
			let source = ordered.record.column().source;
			if ordered.leads_cycle {
				leaders.push((color, source));
			}
			bound = Some(source);
		}
	}
	Ok(leaders)
}
const TURN: Option<(f64, f64)> = Some((0.7, -0.4));

#[gtest]
fn a_whole_shard_marks_each_cycle_minimum_as_its_leader() -> googletest::Result<()> {
	let directory = ShardDirectory::new(whole(
		3,
		&[
			// 0 → 5 → 2 → 0 visits its members out of order; 3 is a fixed point.
			&[(0, 5, TURN), (5, 2, TURN), (2, 0, None), (3, 3, TURN)],
			&[(6, 1, TURN), (1, 6, None)],
		],
	)?)?;
	expect_that!(leaders(&directory)?, eq(&vec![(0, 0), (0, 3), (1, 1)]));
	expect_that!(directory.reverse(0, 5)?, some(eq(0)));
	expect_that!(directory.reverse(0, 0)?, some(eq(2)));
	expect_that!(directory.reverse(1, 0)?, none());
	expect_that!(
		directory.forward(1, 6)?.map(|r| r.column().destination),
		some(eq(1))
	);
	expect_that!(directory.forward(1, 0)?, none());
	Ok(())
}
#[gtest]
fn a_shard_directory_rejects_partial_duplicate_and_open_permutations() -> googletest::Result<()> {
	let cycle: &[Column] = &[(0, 2, TURN), (2, 0, None)];
	expect_that!(
		ShardDirectory::new(shard(2, &[cycle], CyclicPartition::new(0, 2)?)?),
		err(displays_as(contains_substring("whole shard")))
	);
	expect_that!(
		ShardDirectory::new(whole(2, &[&[(0, 1, TURN), (1, 1, None)]])?),
		err(displays_as(contains_substring("duplicate destination")))
	);
	expect_that!(
		ShardDirectory::new(whole(2, &[&[(0, 1, TURN), (1, 2, TURN)]])?),
		err(displays_as(contains_substring("open path")))
	);
	Ok(())
}

fn sparse(
	rows: usize,
	cols: usize,
	entries: Vec<(usize, usize, Complex64)>,
) -> quest_qsvt::Result<MatchingEncoding> {
	let matrix = SparseMatrix::from_triplets(
		rows,
		cols,
		SparseFormat::Csr,
		entries,
		SparseLimits::default(),
	)?;
	MatchingEncoding::from_sparse(&matrix, NumericalPolicy::default())
}
/// Four entries of a 3×5 matrix, with a completed path and two colours.
fn rectangular() -> quest_qsvt::Result<MatchingEncoding> {
	sparse(
		3,
		5,
		vec![
			(1, 0, Complex64::new(0.3, 0.4)),
			(2, 1, Complex64::new(-0.8, 0.1)),
			(0, 2, Complex64::new(0.0, 0.5)),
			(0, 4, Complex64::new(0.2, -0.7)),
		],
	)
}
/// One colour whose permutation maps each listed source to the next, cyclically.
fn one_cycle(members: &[usize]) -> quest_qsvt::Result<MatchingEncoding> {
	let mut entries = Vec::new();
	for (i, (&source, &destination)) in members
		.iter()
		.zip(members.iter().cycle().skip(1))
		.enumerate()
	{
		let x = real(i)?;
		entries.push((
			destination,
			source,
			Complex64::from_polar(1.0 / (1.0 + x), x),
		));
	}
	sparse(8, 8, entries)
}
/// One colour of an encoding as a matching encoding of its own.
fn color_directory(
	encoding: &MatchingEncoding,
	color: usize,
) -> quest_qsvt::Result<ShardDirectory> {
	let header = encoding.header();
	let mut coverage = RecordCoverage::default();
	let mut records = Vec::new();
	for record in encoding.directory().shard().records() {
		let column = record.column();
		if column.color == color {
			let record = if record.is_edge() {
				FrozenMatchingRecord::edge(
					0,
					column.source,
					column.destination,
					record.theta(),
					record.phase_angle(),
				)?
			} else {
				FrozenMatchingRecord::completion(0, column.source, column.destination)
			};
			coverage.add(&record)?;
			records.push(record);
		}
	}
	ShardDirectory::new(MatchingShard::from_parts(
		MatchingHeader {
			color_qubits: 0,
			num_colors: 1,
			alpha: header.beta,
			record_count: coverage.count,
			record_digest: coverage.digest,
			..header
		},
		CyclicPartition::new(0, 1)?,
		records,
		NumericalPolicy::default(),
	)?)
}
fn fixtures() -> quest_qsvt::Result<Vec<MatchingEncoding>> {
	let diagonal = [0.0, 1.0, 2.0, 3.0]
		.into_iter()
		.enumerate()
		.map(|(i, x)| (i, i, Complex64::new(0.25, x)))
		.collect();
	Ok(vec![
		rectangular()?,
		one_cycle(&[0, 1, 2, 3, 4, 5, 6, 7])?,
		one_cycle(&[0, 5, 2, 7, 1, 6])?,
		sparse(4, 4, diagonal)?,
		sparse(2, 3, vec![])?,
		MatchingEncoding::new(
			color_directory(&rectangular()?, 1)?,
			ReplayLimits::default(),
		)?,
	])
}

#[gtest]
fn the_gate_stream_applies_the_direct_kernel_in_both_orientations() -> googletest::Result<()> {
	for encoding in fixtures()? {
		portfolio_support::stream_matches_reference(&encoding, |state, adjoint| {
			encoding.apply_reference(state, adjoint, NumericalPolicy::default())
		})?;
	}
	Ok(())
}
#[gtest]
fn the_adjoint_stream_reverses_the_forward_stream_exactly() -> googletest::Result<()> {
	for encoding in fixtures()? {
		let [mut forward, mut adjoint] = [Vec::new(), Vec::new()];
		for (orientation, gates) in [(false, &mut forward), (true, &mut adjoint)] {
			encoding.visit_replay(orientation, &mut |gate| {
				gates.push(gate);
				Ok(())
			})?;
		}
		let reversed: Vec<_> = forward
			.iter()
			.rev()
			.map(|&gate| ReplayGate {
				kind: match gate.kind {
					ReplayKind::Ry(angle) => ReplayKind::Ry(-angle),
					ReplayKind::Phase(angle) => ReplayKind::Phase(-angle),
					kind @ (ReplayKind::H | ReplayKind::X) => kind,
				},
				..gate
			})
			.collect();
		expect_that!(adjoint, eq(&reversed));
		expect_that!(encoding.statistics().gates, eq(forward.len()));
	}
	Ok(())
}
#[gtest]
fn an_ascending_cycle_costs_linearly_many_lookups() -> googletest::Result<()> {
	const L: usize = 4096;
	let shift: Vec<Column> = (0..L).map(|i| (i, (i + 1) % L, TURN)).collect();
	let encoding = MatchingEncoding::new(
		ShardDirectory::new(whole(12, &[&shift])?)?,
		ReplayLimits::default(),
	)?;
	// With R records in one color: the scan makes R + 1 ordered lookups, one
	// replay 2(R + 1) + ΣL and each checked dry run a further R + ΣL. That is
	// 14 L + 7 over the scan, two dry runs and one replay.
	expect_that!(encoding.statistics().queries, eq(57_351));
	Ok(())
}
#[gtest]
fn every_path_derives_its_descriptor_from_the_header() -> googletest::Result<()> {
	let encoding = rectangular()?;
	let shard = MatchingShard::from_encoding(
		&encoding,
		CyclicPartition::new(0, 1)?,
		NumericalPolicy::default(),
	)?;
	let header = shard.header();
	let loaded = MatchingEncoding::new(ShardDirectory::new(shard)?, ReplayLimits::default())?;
	let expected = EncodingDescriptor::from_matching_header(header)?;
	expect_that!(encoding.header(), eq(header));
	expect_that!(encoding.descriptor()?, eq(&expected));
	expect_that!(loaded.descriptor()?, eq(&expected));
	Ok(())
}

/// One chosen answer of a directory, replaced by a lie.
#[derive(Clone, Debug)]
enum Fault {
	Header(MatchingHeader),
	/// The traversal's answer in one orientation where it would return this source.
	Next {
		color: usize,
		source: usize,
		reverse: bool,
		answer: OrderedRecord,
	},
	Forward {
		color: usize,
		source: usize,
		destination: usize,
	},
	Reverse {
		color: usize,
		destination: usize,
		source: usize,
	},
}
#[derive(Debug)]
struct Faulty<D> {
	inner: D,
	faults: Vec<Fault>,
}
impl<D: MatchingDirectory> MatchingDirectory for Faulty<D> {
	fn header(&self) -> MatchingHeader {
		self.faults
			.iter()
			.find_map(|fault| match fault {
				Fault::Header(header) => Some(*header),
				_ => None,
			})
			.unwrap_or_else(|| self.inner.header())
	}
	fn retained_bytes(&self) -> quest_qsvt::Result<usize> {
		self.inner.retained_bytes()
	}
	fn query_work_bound(&self) -> usize {
		self.inner.query_work_bound()
	}
	fn next_record(
		&self,
		color: usize,
		bound: Option<usize>,
		reverse: bool,
	) -> quest_qsvt::Result<Option<OrderedRecord>> {
		let truth = self.inner.next_record(color, bound, reverse)?;
		let asked = truth.map(|ordered| (color, ordered.record.column().source, reverse));
		Ok(self
			.faults
			.iter()
			.find_map(|fault| match *fault {
				Fault::Next {
					color,
					source,
					reverse,
					answer,
				} if asked == Some((color, source, reverse)) => Some(answer),
				_ => None,
			})
			.or(truth))
	}
	fn forward(
		&self,
		color: usize,
		source: usize,
	) -> quest_qsvt::Result<Option<FrozenMatchingRecord>> {
		let lie = self.faults.iter().find_map(|fault| match *fault {
			Fault::Forward {
				color: c,
				source: s,
				destination,
			} if (c, s) == (color, source) => Some(FrozenMatchingRecord::completion(c, s, destination)),
			_ => None,
		});
		Ok(lie.or(self.inner.forward(color, source)?))
	}
	fn reverse(&self, color: usize, destination: usize) -> quest_qsvt::Result<Option<usize>> {
		let lie = self.faults.iter().find_map(|fault| match *fault {
			Fault::Reverse {
				color: c,
				destination: d,
				source,
			} if (c, d) == (color, destination) => Some(source),
			_ => None,
		});
		Ok(lie.or(self.inner.reverse(color, destination)?))
	}
}
/// Admission must fail for the stated reason, with no gate reaching a visitor.
fn rejects<D: MatchingDirectory>(directory: D, limits: ReplayLimits, name: &str, reason: &str) {
	let mut gates = 0;
	let outcome = MatchingEncoding::new(directory, limits).and_then(|encoding| {
		encoding.visit_replay(false, &mut |_| {
			gates += 1;
			Ok(())
		})
	});
	expect_that!(
		outcome,
		err(displays_as(contains_substring(reason))),
		"{name}"
	);
	expect_that!(gates, eq(0), "{name}");
}
/// Two colors: 0 → 5 → 2 → 0 with the fixed point 3, then 1 → 6 → 1.
fn two_colors() -> quest_qsvt::Result<ShardDirectory> {
	ShardDirectory::new(whole(
		3,
		&[
			&[(0, 5, TURN), (5, 2, TURN), (2, 0, None), (3, 3, TURN)],
			&[(1, 6, TURN), (6, 1, None)],
		],
	)?)
}

#[gtest]
fn admission_rejects_a_lying_directory_before_any_gate() -> googletest::Result<()> {
	let honest = two_colors()?;
	let header = honest.header();
	let find = |color: usize, source: usize| {
		let bound = source.checked_sub(1);
		honest
			.next_record(color, bound, false)
			.map(|ordered| ordered.unwrap())
	};
	let flagged = |source: usize, reverse: bool, leads_cycle: bool| {
		find(0, source).map(|ordered| Fault::Next {
			color: 0,
			source,
			reverse,
			answer: OrderedRecord {
				leads_cycle,
				..ordered
			},
		})
	};
	let replaced = |source: usize, record: FrozenMatchingRecord| Fault::Next {
		color: 0,
		source,
		reverse: false,
		answer: OrderedRecord {
			record,
			leads_cycle: false,
		},
	};
	let forward = |source, destination| Fault::Forward {
		color: 0,
		source,
		destination,
	};
	let reverse = |destination, source| Fault::Reverse {
		color: 0,
		destination,
		source,
	};
	let cases = [
		(
			"a member flagged as leader",
			vec![flagged(2, false, true)?],
			"leader exceeds a member",
		),
		(
			"a member flagged as leader in the descending traversal",
			vec![flagged(2, true, true)?],
			"leader exceeds a member",
		),
		(
			"an unflagged cycle",
			vec![flagged(0, false, false)?],
			"cycles differ from its records",
		),
		(
			"an unflagged cycle in the descending traversal",
			vec![flagged(0, true, false)?],
			"cycles differ from its records",
		),
		(
			"an unflagged fixed point",
			vec![flagged(3, false, false)?],
			"cycles differ from its records",
		),
		(
			"forward and reverse disagree",
			vec![reverse(5, 3)],
			"forward and reverse disagree",
		),
		(
			"a lookup differs from the traversal",
			vec![forward(0, 2)],
			"forward lookup",
		),
		(
			"a forward lookup leaves the touched set",
			vec![forward(5, 7)],
			"cycle leaves its records",
		),
		(
			"a walk that never returns to its leader",
			vec![
				forward(5, 7),
				reverse(7, 5),
				forward(7, 6),
				reverse(6, 7),
				forward(6, 4),
				reverse(4, 6),
				forward(4, 1),
				reverse(1, 4),
				forward(1, 2),
				reverse(2, 1),
				forward(2, 3),
				reverse(3, 2),
			],
			"cycle does not close",
		),
		(
			"a traversal that repeats a source",
			vec![replaced(2, find(0, 0)?.record)],
			"traversal order",
		),
		(
			"a traversal that changes color",
			vec![replaced(2, FrozenMatchingRecord::completion(1, 2, 0))],
			"traversal order",
		),
		(
			"a record outside the header's domain",
			vec![replaced(2, FrozenMatchingRecord::completion(0, 2, 8))],
			"outside its header",
		),
		(
			"a header with fewer records",
			vec![Fault::Header(MatchingHeader {
				record_count: 5,
				..header
			})],
			"excess records",
		),
		(
			"a header with more records",
			vec![Fault::Header(MatchingHeader {
				record_count: 7,
				..header
			})],
			"differ from their header",
		),
		(
			"a header with another digest",
			vec![Fault::Header(MatchingHeader {
				record_digest: header.record_digest ^ 1,
				..header
			})],
			"differ from their header",
		),
	];
	for (name, faults, reason) in cases {
		let inner = honest.clone();
		rejects(
			Faulty { inner, faults },
			ReplayLimits::default(),
			name,
			reason,
		);
	}
	Ok(())
}
#[gtest]
fn admission_rejects_each_exceeded_limit_before_any_gate() -> googletest::Result<()> {
	let directory = two_colors()?;
	let cost = MatchingEncoding::new(directory.clone(), ReplayLimits::default())?.statistics();
	let exact = ReplayLimits {
		max_bytes: cost.retained_bytes,
		max_queries: cost.queries,
		max_work: cost.work,
		max_gates: cost.gates,
	};
	expect_that!(
		MatchingEncoding::new(directory.clone(), exact)?.statistics(),
		eq(cost)
	);
	for (name, limits) in [
		(
			"queries",
			ReplayLimits {
				max_queries: cost.queries - 1,
				..exact
			},
		),
		(
			"work",
			ReplayLimits {
				max_work: cost.work - 1,
				..exact
			},
		),
		(
			"gates",
			ReplayLimits {
				max_gates: cost.gates - 1,
				..exact
			},
		),
		(
			"bytes",
			ReplayLimits {
				max_bytes: cost.retained_bytes - 1,
				..exact
			},
		),
	] {
		rejects(
			directory.clone(),
			limits,
			name,
			&format!("matching replay {name}"),
		);
	}
	Ok(())
}
#[gtest]
fn record_hashes_are_charged_before_the_first_is_computed() -> googletest::Result<()> {
	let directory = two_colors()?;
	let hash = quest_qsvt::matching::record_fingerprint_work(7)?;
	let encoding = MatchingEncoding::new(directory.clone(), ReplayLimits::default())?;
	expect_that!(encoding.statistics().work, ge(6 * hash));
	rejects(
		directory,
		ReplayLimits {
			max_work: hash - 1,
			..ReplayLimits::default()
		},
		"one hash",
		"matching replay work",
	);
	Ok(())
}
#[gtest]
fn large_padding_replays_in_constant_workspace() -> googletest::Result<()> {
	let encoding = rectangular()?;
	let header = MatchingHeader {
		rows: 1 << 40,
		cols: 1 << 40,
		system_qubits: 40,
		..encoding.header()
	};
	let padded = MatchingEncoding::new(
		ShardDirectory::new(MatchingShard::from_parts(
			header,
			CyclicPartition::new(0, 1)?,
			encoding.directory().shard().records().to_vec(),
			NumericalPolicy::default(),
		)?)?,
		ReplayLimits::default(),
	)?;
	let mut gates = 0;
	padded.visit_replay(false, &mut |_| {
		gates += 1;
		Ok(())
	})?;
	expect_that!(gates, lt(512));
	expect_that!(padded.retained_bytes()?, lt(16_384));
	expect_that!(
		padded.clone().retained_bytes()?,
		eq(padded.retained_bytes()?)
	);
	Ok(())
}
#[gtest]
fn retained_capacity_counts_against_the_byte_limit() -> googletest::Result<()> {
	let encoding = rectangular()?;
	let mut records = encoding.directory().shard().records().to_vec();
	records.reserve_exact(131_072);
	let directory = ShardDirectory::new(MatchingShard::from_parts(
		encoding.header(),
		CyclicPartition::new(0, 1)?,
		records,
		NumericalPolicy::default(),
	)?)?;
	rejects(
		directory,
		ReplayLimits {
			max_bytes: 16_384,
			..ReplayLimits::default()
		},
		"spare capacity",
		"matching replay bytes",
	);
	Ok(())
}
