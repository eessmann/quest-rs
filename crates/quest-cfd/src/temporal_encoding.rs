//! Explicit coherent temporal interpolation with constant retained recipe storage.
//!
//! The rectangular map sums DG amplitudes before probabilities. Arithmetic
//! matching directories replace a stored matrix, but their classical scans and
//! controlled primitive streams are still admitted and charged.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "Checked dimensions bound fixed three-node arithmetic matching recipes"
)]
use crate::{
	CfdError,
	temporal_layout::{TemporalLayout, TemporalNodeSide},
	temporal_observation::TemporalInterpolation,
};
use quest_qsvt::{
	Complex64, EncodingDescriptor, FrozenMatchingRecord, MatchingEncoding, MatchingHeader,
	NumericalPolicy, RecordCoverage, ReplayEncoding, ReplayGate,
	matching_directory::{MatchingDirectory, OrderedRecord, ReplayLimits},
};

/// Classical construction and each complete replay have separate explicit caps.
#[derive(Clone, Copy, Debug)]
pub struct TemporalEncodingLimits {
	pub max_history_dimension: usize,
	/// Includes recipe/header construction and the shared replay admission model.
	pub max_preparation_work: usize,
	pub replay: ReplayLimits,
}
impl Default for TemporalEncodingLimits {
	fn default() -> Self {
		Self {
			max_history_dimension: 1_048_576,
			max_preparation_work: 100_000_000,
			replay: ReplayLimits::default(),
		}
	}
}
/// Counts describe construction plus one admitted replay, never a free oracle.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct TemporalEncodingResources {
	pub configuration_dimension: usize,
	pub history_dimension: usize,
	pub record_count: usize,
	pub padded_matching_labels: usize,
	pub normalization: f64,
	/// Conservative metadata scan plus shared admission/replay work units.
	pub preparation_work: usize,
	pub replay_gates: usize,
	pub resource_queries: usize,
	pub retained_bytes: usize,
	/// Norm bound for the stored rectangular interpolation map, before division by alpha.
	pub interpolation_norm_upper_bound: f64,
}
/// Computes each colour's records on demand from its start, weight and angles.
#[derive(Clone, Debug)]
struct TemporalDirectory {
	header: MatchingHeader,
	starts: [usize; 3],
	weights: [f64; 3],
	theta: [f64; 3],
	phase: [f64; 3],
	nodes: usize,
}
const fn invalid() -> CfdError {
	CfdError::InvalidInput("temporal encoding shape/work/storage overflow")
}
fn add(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_add(b).ok_or_else(invalid)
}
fn mul(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_mul(b).ok_or_else(invalid)
}
fn word(n: usize) -> Result<u64, CfdError> {
	u64::try_from(n).map_err(|_| invalid())
}
fn hash(mut current: u64, word: u64) -> u64 {
	for byte in word.to_le_bytes() {
		current = (current ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
	}
	current
}
impl TemporalDirectory {
	fn active(&self, color: usize) -> bool {
		color < self.nodes && self.weights[color] != 0.
	}
	/// The frozen record of one touched column, built from the colour's angles.
	fn record(
		&self,
		color: usize,
		source: usize,
	) -> quest_qsvt::Result<Option<FrozenMatchingRecord>> {
		if !self.active(color) {
			return Ok(None);
		}
		let start = self.starts[color];
		let n = self.header.rows;
		Ok(if source >= start && source - start < n {
			Some(FrozenMatchingRecord::edge(
				color,
				source,
				source - start,
				self.theta[color],
				self.phase[color],
			)?)
		} else if start > 0 && source < n {
			Some(FrozenMatchingRecord::completion(
				color,
				source,
				start + source,
			))
		} else {
			None
		})
	}
}
impl MatchingDirectory for TemporalDirectory {
	fn header(&self) -> MatchingHeader {
		self.header
	}
	fn retained_bytes(&self) -> quest_qsvt::Result<usize> {
		Ok(size_of::<Self>())
	}
	fn query_work_bound(&self) -> usize {
		512
	}
	fn next_record(
		&self,
		color: usize,
		bound: Option<usize>,
		reverse: bool,
	) -> quest_qsvt::Result<Option<OrderedRecord>> {
		if color >= self.header.num_colors {
			return Err(quest_qsvt::Error::Encoding("temporal matching color"));
		}
		if !self.active(color) {
			return Ok(None);
		}
		let n = self.header.rows;
		let start = self.starts[color];
		// The two source intervals are disjoint unless this is the identity block.
		let ranges = if start == 0 {
			[(0, n), (0, 0)]
		} else {
			[(0, n), (start, start + n)]
		};
		let mut candidate = None;
		for (lo, hi) in ranges {
			if lo == hi {
				continue;
			}
			let value = if reverse {
				let upper = bound.map_or(hi, |b| b.min(hi));
				(upper > lo).then(|| upper - 1)
			} else {
				let lower = bound.map_or(Some(lo), |b| b.checked_add(1).map(|x| x.max(lo)));
				lower.filter(|&x| x < hi)
			};
			if let Some(v) = value {
				candidate =
					Some(candidate.map_or(
						v,
						|old: usize| if reverse { old.max(v) } else { old.min(v) },
					));
			}
		}
		let record = candidate.map_or(Ok(None), |i| self.record(color, i))?;
		// Every cycle is a fixed point or a transposition.
		Ok(record.map(|record| OrderedRecord {
			record,
			leads_cycle: record.column().source <= record.column().destination,
		}))
	}
	fn forward(
		&self,
		color: usize,
		source: usize,
	) -> quest_qsvt::Result<Option<FrozenMatchingRecord>> {
		if color >= self.header.num_colors || source >= self.header.system_dimension()? {
			return Err(quest_qsvt::Error::Encoding("temporal forward index"));
		}
		self.record(color, source)
	}
	fn reverse(&self, color: usize, destination: usize) -> quest_qsvt::Result<Option<usize>> {
		// Every completion is an identity or a transposition, hence self-inverse.
		Ok(self
			.forward(color, destination)?
			.map(|r| r.column().destination))
	}
}

/// Owning block encoding of `C[i, history_index(i,a)] = weight[a]`.
///
/// Source storage is constant in the configuration dimension. The emitted circuit
/// explicitly enumerates its controlled rotations and completed transpositions;
/// no logarithmic query-cost claim is made. Successful output is `C z / alpha`.
/// Its probability is `||C z||²/alpha²` for a normalized input in the right
/// logical subspace. Joint inverse/workspace selection is an additional obligation.
#[derive(Clone, Debug)]
pub struct TemporalEncoding {
	encoding: MatchingEncoding<TemporalDirectory>,
	resources: TemporalEncodingResources,
	layout: TemporalLayout,
	physical_time: f64,
	slab: usize,
	side: TemporalNodeSide,
}
impl TemporalEncoding {
	/// Construct the complete unitary including unused labels, failure sectors and padding.
	/// Coefficients are stored binary64 interpolation values; rounding/physical time
	/// consistency is not certified by the matching identity.
	/// # Errors
	/// Rejects shape, arithmetic, work/storage/query/gate caps before returning an owner.
	#[allow(
		clippy::too_many_lines,
		reason = "Keep pre-scan admission, frozen records and whole-stream admission together"
	)]
	pub fn new(
		interpolation: &TemporalInterpolation,
		limits: TemporalEncodingLimits,
	) -> Result<Self, CfdError> {
		let selected = interpolation.weights();
		let layout = selected.layout();
		let n = layout.configuration_dimension();
		let h = layout.dimension();
		let q = layout.nodes_per_slab();
		if h > limits.max_history_dimension {
			return Err(invalid());
		}
		let nodes = selected.weights();
		let mut starts = [0; 3];
		let mut weights = [0.; 3];
		let mut theta = [0.; 3];
		let mut phase = [0.; 3];
		let mut count = 0;
		let mut beta = 0_f64;
		for a in 0..q {
			starts[a] = layout.node(selected.slab(), a)?.node_block().start;
			weights[a] = nodes[a];
			beta = beta.max(nodes[a].abs());
			if nodes[a] != 0. {
				count = add(count, mul(n, if starts[a] == 0 { 1 } else { 2 })?)?;
			}
		}
		if beta == 0. {
			return Err(invalid());
		}
		let metadata_work = add(4096, mul(add(count, mul(n, q)?)?, 4096)?)?;
		let remaining = limits
			.max_preparation_work
			.checked_sub(metadata_work)
			.ok_or_else(invalid)?;
		let mut replay = limits.replay;
		replay.max_work = replay.max_work.min(remaining);
		replay.max_bytes = replay
			.max_bytes
			.checked_sub(size_of::<Self>())
			.ok_or_else(invalid)?;
		let system = h.checked_next_power_of_two().ok_or_else(invalid)?;
		let labels = q.next_power_of_two();
		let alpha = beta * f64::from(u32::try_from(labels).map_err(|_| invalid())?);
		for a in 0..q {
			if weights[a] != 0. {
				theta[a] = 2. * (weights[a].abs() / beta).clamp(0., 1.).acos();
				phase[a] = if weights[a] < 0. {
					std::f64::consts::PI
				} else {
					0.
				};
			}
		}
		let header = MatchingHeader {
			rows: n,
			cols: h,
			system_qubits: usize::try_from(system.ilog2()).map_err(|_| invalid())?,
			color_qubits: usize::try_from(labels.ilog2()).map_err(|_| invalid())?,
			num_colors: labels,
			beta,
			alpha,
			source_identity: 0,
			record_count: count,
			record_digest: 0,
		};
		header.validate()?;

		let mut directory = TemporalDirectory {
			header,
			starts,
			weights,
			theta,
			phase,
			nodes: q,
		};
		// Same canonical row-major represented-matrix fingerprint as the stored baseline.
		let mut identity = hash(hash(0xcbf2_9ce4_8422_2325, word(n)?), word(h)?);
		for i in 0..n {
			for a in 0..q {
				if weights[a] != 0. {
					for w in [word(i)?, word(starts[a] + i)?, weights[a].to_bits(), 0] {
						identity = hash(identity, w);
					}
				}
			}
		}
		directory.header.source_identity = identity;
		let mut coverage = RecordCoverage::default();
		for color in 0..q {
			let mut previous = None;
			while let Some(OrderedRecord { record, .. }) =
				directory.next_record(color, previous, false)?
			{
				coverage.add(&record)?;
				previous = Some(record.column().source);
			}
		}
		directory.header.record_digest = coverage.digest;
		let encoding = MatchingEncoding::new(directory, replay)?;
		let replay_counts = encoding.statistics();
		let retained_bytes = add(encoding.retained_bytes()?, size_of::<Self>())?;
		if retained_bytes > limits.replay.max_bytes {
			return Err(invalid());
		}
		let resources = TemporalEncodingResources {
			configuration_dimension: n,
			history_dimension: h,
			record_count: count,
			padded_matching_labels: labels,
			normalization: alpha,
			preparation_work: add(metadata_work, replay_counts.work)?,
			replay_gates: replay_counts.gates,
			resource_queries: replay_counts.queries,
			retained_bytes,
			interpolation_norm_upper_bound: selected.norm_upper_bound(),
		};
		Ok(Self {
			encoding,
			resources,
			layout,
			physical_time: selected.time(),
			slab: selected.slab(),
			side: selected.side(),
		})
	}
	/// The admitted scalar facts, from which the descriptor is derived.
	#[must_use]
	pub const fn header(&self) -> MatchingHeader {
		self.encoding.header()
	}
	/// Apply the whole unitary with the direct matching kernel, which never
	/// emits a gate and so verifies the gate stream independently (ADR-0002).
	/// # Errors
	/// Rejects shape, storage and nonfinite amplitudes.
	pub fn apply_reference(
		&self,
		state: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> quest_qsvt::Result<()> {
		self.encoding.apply_reference(state, adjoint, policy)
	}
	#[must_use]
	pub const fn resources(&self) -> TemporalEncodingResources {
		self.resources
	}
	/// The layout of the histories this encoding projects.
	#[must_use]
	pub const fn layout(&self) -> TemporalLayout {
		self.layout
	}
	#[must_use]
	pub const fn physical_time(&self) -> f64 {
		self.physical_time
	}
	/// Explicit slab distinguishes the two possible DG traces at a shared time.
	#[must_use]
	pub const fn slab(&self) -> usize {
		self.slab
	}
	/// Position within the selected slab, including one-sided endpoint traces.
	#[must_use]
	pub const fn side(&self) -> TemporalNodeSide {
		self.side
	}
}
impl ReplayEncoding for TemporalEncoding {
	fn descriptor(&self) -> quest_qsvt::Result<EncodingDescriptor> {
		self.encoding.descriptor()
	}
	fn retained_bytes(&self) -> quest_qsvt::Result<usize> {
		Ok(self.resources.retained_bytes)
	}
	/// The inherent direct kernel, independent of the gate stream.
	fn apply_reference(
		&self,
		block: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> quest_qsvt::Result<()> {
		self.apply_reference(block, adjoint, policy)
	}
	fn visit_replay(
		&self,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> quest_qsvt::Result<()>,
	) -> quest_qsvt::Result<()> {
		self.encoding.visit_replay(adjoint, visitor)
	}
}
