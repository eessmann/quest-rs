//! Stored-matching per-color rescaling through one matching directory per color.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Bounded per-color angle rescaling and fixed record storage factors"
)]
use super::{PortfolioLimits, PortfolioResources, WeightedLcu, add, admit, bits, count, hash, mul};
use crate::matching::{
	CyclicPartition, FrozenMatchingRecord, MatchingEncoding, MatchingHeader, MatchingShard,
	RecordCoverage,
};
use crate::matching_directory::{ReplayLimits, ShardDirectory};
use crate::replay::{EncodingDescriptor, ReplayEncoding, ReplayGate, replay_reference};
use crate::{Complex64, Error, NumericalPolicy, Result};
use std::sync::Arc;
#[derive(Clone, Debug)]
enum Source {
	Weighted(WeightedLcu<MatchingEncoding>),
	Zero(MatchingEncoding),
}
#[derive(Debug)]
struct Data {
	source: Source,
	descriptor: EncodingDescriptor,
	resources: PortfolioResources,
	bounds: Vec<f64>,
}
/// The entry's share of the common bound, or `None` for a completion column. An
/// angle of π leaves nothing in the success sector: the entry is an explicit zero.
fn share(record: &FrozenMatchingRecord) -> Option<f64> {
	record.is_edge().then(|| {
		if record.theta() < std::f64::consts::PI {
			record.column().cosine
		} else {
			0.0
		}
	})
}
/// One color of an encoding, rescaled from the common bound to its own largest
/// entry, `scale` of the common one.
fn rescale(
	base: MatchingHeader,
	color: usize,
	records: &[FrozenMatchingRecord],
	scale: f64,
	policy: NumericalPolicy,
) -> Result<ShardDirectory> {
	let mut rescaled = crate::matching::reserve(records.len())?;
	let mut coverage = RecordCoverage::default();
	for record in records {
		let column = record.column();
		// Angles first: the column is derived from the rescaled rotation angle.
		let record = match share(record) {
			Some(share) => FrozenMatchingRecord::edge(
				0,
				column.source,
				column.destination,
				2.0 * (share / scale).clamp(0.0, 1.0).acos(),
				record.phase_angle(),
			)?,
			None => FrozenMatchingRecord::completion(0, column.source, column.destination),
		};
		coverage.add(&record)?;
		rescaled.push(record);
	}
	let beta = base.beta * scale;
	let header = MatchingHeader {
		color_qubits: 0,
		num_colors: 1,
		beta,
		alpha: beta,
		source_identity: hash([
			base.source_identity,
			u64::try_from(color).map_err(|_| Error::Budget("matching color identity"))?,
		]),
		record_count: coverage.count,
		record_digest: coverage.digest,
		..base
	};
	ShardDirectory::new(MatchingShard::from_parts(
		header,
		CyclicPartition::new(0, 1)?,
		rescaled,
		policy,
	)?)
}
/// Stored-matching LCU with alpha equal to the sum of each color's maximum magnitude.
///
/// Magnitudes are read back from the frozen angles, so they carry the parent's
/// binary64 rounding. The bounded local baseline derives independent owning
/// records; it does not change producer/persisted normalizations.
#[derive(Clone, Debug)]
pub struct PerMatchingBounds(Arc<Data>);
impl PerMatchingBounds {
	/// # Errors
	/// Rejects retained parent/child records, preparation, query and work budgets.
	pub fn new(base: &MatchingEncoding, l: PortfolioLimits) -> Result<Self> {
		let records = base.directory().shard().records();
		let peak = add(
			base.retained_bytes()?,
			add(
				mul(records.len(), size_of::<FrozenMatchingRecord>() * 2)?,
				4096,
			)?,
		)?;
		if peak > l.max_bytes || records.len() > l.max_table_entries {
			return Err(Error::Budget("per-matching construction records"));
		}
		let mut terms = crate::matching::reserve(base.num_colors())?;
		let mut bounds = crate::matching::reserve(base.num_colors())?;
		let mut directory_work = 0;
		let mut directory_queries = 0;
		let mut bytes = base.retained_bytes()?;
		for records in records.chunk_by(|a, b| a.column().color == b.column().color) {
			let color = records.first().map_or(0, |record| record.column().color);
			let scale = records.iter().filter_map(share).fold(0.0_f64, f64::max);
			if scale == 0.0 {
				continue;
			}
			let max_bytes = l.max_bytes.saturating_sub(bytes);
			let source = MatchingEncoding::new(
				rescale(
					base.header(),
					color,
					records,
					scale,
					NumericalPolicy { max_bytes },
				)?,
				ReplayLimits {
					max_bytes,
					max_work: l.max_compile_work.saturating_sub(directory_work),
					max_queries: l.max_compile_work,
					max_gates: l.max_gates,
				},
			)?;
			let statistics = source.statistics();
			directory_work = add(directory_work, statistics.work)?;
			directory_queries = add(directory_queries, statistics.queries)?;
			bytes = add(bytes, statistics.retained_bytes)?;
			bounds.push(source.beta());
			terms.push((Complex64::new(1.0, 0.0), source));
		}
		let (source, mut descriptor, mut resources) = if terms.is_empty() {
			let resources = PortfolioResources {
				elementary_gates: count(base, l)?,
				retained_bytes: base.retained_bytes()?,
				construction_peak_bytes: peak,
				..PortfolioResources::default()
			};
			(Source::Zero(base.clone()), base.descriptor()?, resources)
		} else {
			let e = WeightedLcu::new(
				terms,
				PortfolioLimits {
					max_bytes: l.max_bytes.saturating_sub(base.retained_bytes()?),
					max_compile_work: l.max_compile_work.saturating_sub(directory_work),
					..l
				},
			)?;
			let d = e.descriptor()?;
			let r = e.resources();
			(Source::Weighted(e), d, r)
		};
		descriptor.source_identity = base.source_identity();
		descriptor.construction_identity =
			hash([descriptor.construction_identity, 0x5045_5243_4f4c_4f52]);
		descriptor.validate()?;
		resources.directory_queries = directory_queries;
		resources.compile_work = add(resources.compile_work, directory_work)?;
		resources.table_entries = add(resources.table_entries, records.len())?;
		resources.retained_bytes = add(
			resources.retained_bytes,
			add(
				size_of::<Data>() + 64,
				mul(bounds.capacity(), size_of::<f64>())?,
			)?,
		)?;
		resources.construction_peak_bytes =
			add(resources.construction_peak_bytes, base.retained_bytes()?)?
				.max(add(resources.retained_bytes, 4096)?);
		admit(resources, l)?;
		let _ = bits(descriptor.layout.num_qubits)?;
		Ok(Self(Arc::new(Data {
			source,
			descriptor,
			resources,
			bounds,
		})))
	}
	#[must_use]
	pub fn bounds(&self) -> &[f64] {
		&self.0.bounds
	}
	#[must_use]
	pub fn resources(&self) -> PortfolioResources {
		self.0.resources
	}
}
impl ReplayEncoding for PerMatchingBounds {
	fn descriptor(&self) -> Result<EncodingDescriptor> {
		Ok(self.0.descriptor.clone())
	}
	fn retained_bytes(&self) -> Result<usize> {
		Ok(self.0.resources.retained_bytes)
	}
	fn apply_reference(
		&self,
		block: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		replay_reference(self, block, adjoint, policy)
	}
	fn visit_replay(
		&self,
		adjoint: bool,
		v: &mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<()> {
		match &self.0.source {
			Source::Weighted(e) => e.visit_replay(adjoint, v),
			Source::Zero(e) => e.visit_replay(adjoint, v),
		}
	}
}
