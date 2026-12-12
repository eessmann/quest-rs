//! Frozen matching records and the scalar facts every rank holds about them.
//!
//! A record's angles are its source of truth; its column is derived from them
//! once, when the record is made, and never recomputed (ADR-0007).
use crate::{Complex64, Error, MatchingEncoding, Result};
use std::ops::{Add, Mul, Sub};

/// Largest admitted disagreement between a decoded column and its angles.
const AGREEMENT: f64 = 1e-12;

/// One completed permutation column and its flag-sector two-by-two rotation.
/// Missing columns are identity permutations with zero success coefficient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchingColumn {
	pub color: usize,
	pub source: usize,
	pub destination: usize,
	pub cosine: f64,
	pub sine: f64,
	pub phase: Complex64,
}
impl MatchingColumn {
	/// Apply the whole flag rotation and phase, or their adjoint, to arbitrary
	/// flag amplitudes. Permutation routing is the caller's separate obligation.
	#[must_use]
	pub fn rotate(self, pair: [Complex64; 2], adjoint: bool) -> [Complex64; 2] {
		if adjoint {
			let success = pair[0].mul(self.phase.conj());
			[
				success.mul(self.cosine).add(pair[1].mul(self.sine)),
				pair[1].mul(self.cosine).sub(success.mul(self.sine)),
			]
		} else {
			[
				(pair[0].mul(self.cosine).sub(pair[1].mul(self.sine))).mul(self.phase),
				pair[0].mul(self.sine).add(pair[1].mul(self.cosine)),
			]
		}
	}
}

/// The scalar facts every rank holds about one matching encoding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchingHeader {
	pub rows: usize,
	pub cols: usize,
	pub system_qubits: usize,
	pub color_qubits: usize,
	pub num_colors: usize,
	pub beta: f64,
	pub alpha: f64,
	/// Source fingerprint; provenance only, not a cryptographic integrity proof.
	pub source_identity: u64,
	/// Number of completed sparse columns in the original encoding.
	pub record_count: usize,
	/// Commutative digest of completed column fields; accidental integrity only.
	pub record_digest: u64,
}
impl MatchingHeader {
	/// Derive the scalar manifest without retaining the complete encoding.
	/// # Errors
	/// Rejects record-count or field representation overflow.
	pub fn from_encoding(encoding: &MatchingEncoding) -> Result<Self> {
		let mut coverage = RecordCoverage::default();
		visit_records(encoding, |record| coverage.add(&record))?;
		Ok(Self {
			rows: encoding.rows(),
			cols: encoding.cols(),
			system_qubits: encoding.system_qubits(),
			color_qubits: encoding.color_qubits(),
			num_colors: encoding.num_colors(),
			beta: encoding.beta(),
			alpha: encoding.normalization().get(),
			source_identity: encoding.source_identity(),
			record_count: coverage.count,
			record_digest: coverage.digest,
		})
	}

	/// The canonical ten words, in HDF5 v2 order: rows, cols, system qubits,
	/// colour qubits, colours, β, α, source identity, record count and digest.
	/// # Errors
	/// Rejects sizes that do not fit a word.
	pub fn to_words(self) -> Result<[u64; 10]> {
		Ok([
			word(self.rows)?,
			word(self.cols)?,
			word(self.system_qubits)?,
			word(self.color_qubits)?,
			word(self.num_colors)?,
			self.beta.to_bits(),
			self.alpha.to_bits(),
			self.source_identity,
			word(self.record_count)?,
			self.record_digest,
		])
	}
	/// Decode untrusted words into a valid header.
	/// # Errors
	/// Rejects unrepresentable sizes and every header [`Self::validate`] rejects.
	pub fn from_words(words: [u64; 10]) -> Result<Self> {
		let [
			rows,
			cols,
			system_qubits,
			color_qubits,
			num_colors,
			beta,
			alpha,
			source_identity,
			record_count,
			record_digest,
		] = words;
		let header = Self {
			rows: index(rows)?,
			cols: index(cols)?,
			system_qubits: index(system_qubits)?,
			color_qubits: index(color_qubits)?,
			num_colors: index(num_colors)?,
			beta: f64::from_bits(beta),
			alpha: f64::from_bits(alpha),
			source_identity,
			record_count: index(record_count)?,
			record_digest,
		};
		header.validate()?;
		Ok(header)
	}

	/// # Errors
	/// Rejects invalid dimensions, widths, normalizations and color padding.
	pub fn validate(self) -> Result<()> {
		let system = self.system_dimension()?;
		let colors = 1usize
			.checked_shl(
				u32::try_from(self.color_qubits).map_err(|_| Error::Budget("shard color width"))?,
			)
			.ok_or(Error::Budget("shard color width"))?;
		if self.rows == 0
			|| self.cols == 0
			|| self.rows.max(self.cols) > system
			|| colors != self.num_colors
			|| !self.beta.is_finite()
			|| self.beta <= 0.0
			|| !self.alpha.is_finite()
			|| self.alpha <= 0.0
		{
			return Err(Error::Encoding("invalid matching shard manifest"));
		}
		let color_count = u32::try_from(colors)
			.map_err(|_| Error::Budget("matching color count representation"))?;
		if self.alpha.to_bits() != self.beta.mul(f64::from(color_count)).to_bits() {
			return Err(Error::Encoding("noncanonical matching normalization"));
		}
		self.num_qubits()?;
		Ok(())
	}
	/// # Errors
	/// Rejects width overflow.
	pub fn system_dimension(self) -> Result<usize> {
		1usize
			.checked_shl(
				u32::try_from(self.system_qubits)
					.map_err(|_| Error::Budget("shard system width"))?,
			)
			.ok_or(Error::Budget("shard system width"))
	}
	/// # Errors
	/// Rejects width overflow.
	pub fn num_qubits(self) -> Result<usize> {
		let width = self
			.system_qubits
			.checked_add(self.color_qubits)
			.and_then(|n| n.checked_add(1))
			.ok_or(Error::Budget("shard width"))?;
		1usize
			.checked_shl(u32::try_from(width).map_err(|_| Error::Budget("shard width"))?)
			.ok_or(Error::Budget("shard width"))?;
		Ok(width)
	}
}

/// One completed column of a matching encoding with the gate angles frozen for it.
///
/// Fields are private: a value of this type always satisfies its own invariants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrozenMatchingRecord {
	column: MatchingColumn,
	theta: f64,
	phase_angle: f64,
	is_edge: bool,
}
impl FrozenMatchingRecord {
	/// A matrix entry's column, derived once from its rotation and phase angles.
	/// # Errors
	/// Rejects non-finite angles and `theta` outside `[0, π]`.
	pub fn edge(
		color: usize,
		source: usize,
		destination: usize,
		theta: f64,
		phase_angle: f64,
	) -> Result<Self> {
		check_angles(theta, phase_angle)?;
		let (sine, cosine) = theta.mul(0.5).sin_cos();
		Ok(Self {
			column: MatchingColumn {
				color,
				source,
				destination,
				cosine,
				sine,
				phase: Complex64::from_polar(1.0, phase_angle),
			},
			theta,
			phase_angle,
			is_edge: true,
		})
	}

	/// A column added only to complete a colour's permutation. Its bits are
	/// canonical: cosine 0, sine 1, phase 1, θ = π and φ = +0.
	#[must_use]
	pub const fn completion(color: usize, source: usize, destination: usize) -> Self {
		Self {
			column: MatchingColumn {
				color,
				source,
				destination,
				cosine: 0.0,
				sine: 1.0,
				phase: Complex64::new(1.0, 0.0),
			},
			theta: std::f64::consts::PI,
			phase_angle: 0.0,
			is_edge: false,
		}
	}

	/// The column derived from the angles when the record was made.
	#[must_use]
	pub const fn column(&self) -> MatchingColumn {
		self.column
	}
	/// The flag rotation angle θ; π for a completion column.
	#[must_use]
	pub const fn theta(&self) -> f64 {
		self.theta
	}
	/// The phase angle φ; +0 for a completion column.
	#[must_use]
	pub const fn phase_angle(&self) -> f64 {
		self.phase_angle
	}
	/// Whether this column carries a matrix entry.
	#[must_use]
	pub const fn is_edge(&self) -> bool {
		self.is_edge
	}

	/// The single range check against a header: the colour is below
	/// `num_colors`, both indices lie in the system, and an edge lies inside
	/// rows × cols.
	/// # Errors
	/// Rejects any index outside the header's ranges.
	pub fn check_domain(&self, header: MatchingHeader) -> Result<()> {
		let c = self.column;
		let system = header.system_dimension()?;
		if c.color >= header.num_colors
			|| c.source >= system
			|| c.destination >= system
			|| (self.is_edge && (c.source >= header.cols || c.destination >= header.rows))
		{
			return Err(Error::Encoding("matching record outside its header"));
		}
		Ok(())
	}

	/// The canonical ten words, in HDF5 v2 order: colour, source, destination,
	/// cosine, sine, phase real and imaginary parts, θ, φ and the edge tag.
	/// # Errors
	/// Rejects indices that do not fit a word.
	pub fn to_words(&self) -> Result<[u64; 10]> {
		let c = self.column;
		Ok([
			word(c.color)?,
			word(c.source)?,
			word(c.destination)?,
			c.cosine.to_bits(),
			c.sine.to_bits(),
			c.phase.re.to_bits(),
			c.phase.im.to_bits(),
			self.theta.to_bits(),
			self.phase_angle.to_bits(),
			u64::from(self.is_edge),
		])
	}

	/// Decode untrusted words, checking every invariant the record owns.
	/// # Errors
	/// Rejects any word that cannot belong to a frozen matching record.
	pub fn from_words(words: [u64; 10]) -> Result<Self> {
		let [
			color,
			source,
			destination,
			cosine,
			sine,
			real,
			imaginary,
			theta,
			phase_angle,
			tag,
		] = words;
		if tag > 1 {
			return Err(Error::Encoding("matching record edge tag above one"));
		}
		check_angles(f64::from_bits(theta), f64::from_bits(phase_angle))?;
		let record = Self {
			column: MatchingColumn {
				color: index(color)?,
				source: index(source)?,
				destination: index(destination)?,
				cosine: f64::from_bits(cosine),
				sine: f64::from_bits(sine),
				phase: Complex64::new(f64::from_bits(real), f64::from_bits(imaginary)),
			},
			theta: f64::from_bits(theta),
			phase_angle: f64::from_bits(phase_angle),
			is_edge: tag == 1,
		};
		if !record.is_edge {
			let canonical = Self::completion(
				record.column.color,
				record.column.source,
				record.column.destination,
			);
			if record.to_words()? != canonical.to_words()? {
				return Err(Error::Encoding("noncanonical completion column"));
			}
			return Ok(record);
		}
		let c = record.column;
		if !within(c.cosine.mul_add(c.cosine, c.sine.mul(c.sine)), 1.0)
			|| !within(c.phase.norm_sqr(), 1.0)
		{
			return Err(Error::Encoding("non-unit matching record column"));
		}
		let (sine, cosine) = record.theta.mul(0.5).sin_cos();
		if !within(c.cosine, cosine)
			|| !within(c.sine, sine)
			|| !within(c.phase.re, record.phase_angle.cos())
			|| !within(c.phase.im, record.phase_angle.sin())
		{
			return Err(Error::Encoding(
				"matching record angles disagree with its column",
			));
		}
		Ok(record)
	}
}

/// Agreement within the fixed admission tolerance; false for any NaN operand.
fn within(actual: f64, expected: f64) -> bool {
	actual.sub(expected).abs() <= AGREEMENT
}
fn check_angles(theta: f64, phase_angle: f64) -> Result<()> {
	if !theta.is_finite() || !phase_angle.is_finite() {
		return Err(Error::Encoding("non-finite matching record angle"));
	}
	if !(0.0..=std::f64::consts::PI).contains(&theta) {
		return Err(Error::Encoding("matching record theta outside [0, pi]"));
	}
	Ok(())
}
fn word(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::Budget("matching record word"))
}
fn index(value: u64) -> Result<usize> {
	usize::try_from(value).map_err(|_| Error::Budget("matching record index"))
}

/// Domain separating the column digest; unchanged since v2 headers were written.
const COLUMN_DIGEST_DOMAIN: u64 = 0x4d43_4f4c_554d_4e32;

/// Count and commutative digest of a set of frozen matching records.
///
/// The digest covers only the seven column words, so v2 header digests and
/// descriptor construction identities stay valid (ADR-0007). It detects
/// accidental corruption, not adversarial changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecordCoverage {
	pub count: usize,
	pub digest: u64,
}
impl RecordCoverage {
	/// Fold one more record into this coverage.
	/// # Errors
	/// Rejects count overflow and unrepresentable indices.
	pub fn add(&mut self, record: &FrozenMatchingRecord) -> Result<()> {
		let words = record.to_words()?;
		let column = words.into_iter().take(7);
		self.count = self
			.count
			.checked_add(1)
			.ok_or(Error::Budget("matching record count"))?;
		self.digest = self
			.digest
			.wrapping_add(crate::record_fingerprint(COLUMN_DIGEST_DOMAIN, column));
		Ok(())
	}
	/// Coverage of the union of two disjoint record sets. Associative and
	/// commutative, so ranks may fold their coverage in any order.
	/// # Errors
	/// Rejects count overflow.
	pub fn combine(self, other: Self) -> Result<Self> {
		Ok(Self {
			count: self
				.count
				.checked_add(other.count)
				.ok_or(Error::Budget("matching record count"))?,
			digest: self.digest.wrapping_add(other.digest),
		})
	}
	/// Whether these records are exactly the ones the header describes.
	/// # Errors
	/// Rejects a count or digest that differs from the header's.
	pub const fn check(self, header: MatchingHeader) -> Result<()> {
		if self.count != header.record_count || self.digest != header.record_digest {
			return Err(Error::Encoding("matching records differ from their header"));
		}
		Ok(())
	}
}

/// A split of a matching encoding's columns by source index modulo a
/// power-of-two count. The only ownership predicate for shards, buckets and
/// the inverse directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CyclicPartition {
	index: usize,
	count: usize,
}
impl CyclicPartition {
	/// # Errors
	/// Rejects a count that is not a power of two and an index not below it.
	pub const fn new(index: usize, count: usize) -> Result<Self> {
		if !count.is_power_of_two() || index >= count {
			return Err(Error::Encoding("invalid cyclic partition"));
		}
		Ok(Self { index, count })
	}
	#[must_use]
	pub const fn index(self) -> usize {
		self.index
	}
	#[must_use]
	pub const fn count(self) -> usize {
		self.count
	}
	/// The index of the part, under this partition's count, that owns `source`.
	#[must_use]
	pub const fn owner(self, source: usize) -> usize {
		source & self.count.wrapping_sub(1)
	}
	/// Whether this part owns the column with this source index.
	#[must_use]
	pub const fn owns(self, source: usize) -> bool {
		self.owner(source) == self.index
	}
	/// Whether every source this part owns belongs to `coarser`.
	#[must_use]
	pub const fn refines(self, coarser: Self) -> bool {
		self.count >= coarser.count && coarser.owns(self.index)
	}
}

/// Build every completed column of an encoding once, where its angles are known.
pub fn visit_records(
	encoding: &MatchingEncoding,
	mut visit: impl FnMut(FrozenMatchingRecord) -> Result<()>,
) -> Result<()> {
	for (color, matching) in encoding.matchings().iter().enumerate() {
		for &(source, destination) in matching.permutation() {
			visit(match matching.entry(source) {
				Some(edge) => {
					FrozenMatchingRecord::edge(color, source, destination, edge.theta, edge.phase)?
				}
				None => FrozenMatchingRecord::completion(color, source, destination),
			})?;
		}
	}
	Ok(())
}
