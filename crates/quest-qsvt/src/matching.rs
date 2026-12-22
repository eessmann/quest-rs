//! The one matching encoding, over any admitted matching directory.
use crate::matching_directory::{
	self, MatchingDirectory, ReplayLimits, ReplayStatistics, ShardDirectory,
};
use crate::{
	Complex64, CyclicPartition, EncodingBuilder, EncodingDescriptor, Error, ExplicitUnitaryPremise,
	FrozenMatchingRecord, Left, LogicalSpace, MatchingHeader, MatchingShard, Normalization,
	NumericalPolicy, ProjectedEncoding, RecordCoverage, ReplayEncoding, ReplayGate, Result, Right,
};
use quest_numerics::SparseMatrix;
use std::{
	ops::{Add, Div, Mul, Sub},
	sync::Arc,
};

/// Numerical provenance; this is not an exact-symbolic or theorem certificate.
#[derive(Clone, Copy, Debug)]
pub struct MatchingErrorMetadata {
	/// Coefficients and trigonometric gate parameters use binary64 arithmetic.
	pub binary64_parameters: bool,
	/// Whole-oracle unitarity follows from controlled gate composition and permutation completion.
	pub gate_construction_premise: bool,
}
/// Owning coherent block encoding A/(K beta), streamed from its matching directory.
///
/// Physical bits are flag bit 0, system bits 1..n, and color bits n+1..n+m.
/// Ancilla-zero packed logical ranges retain every physical row and column.
/// Every value was admitted: its directory agreed with its header and marked
/// each cycle leader before any gate was emitted, and clones share it, so
/// nothing can change it afterwards.
#[derive(Debug)]
pub struct MatchingEncoding<D: MatchingDirectory = ShardDirectory> {
	directory: Arc<D>,
	header: MatchingHeader,
	normalization: Normalization,
	limits: ReplayLimits,
	statistics: ReplayStatistics,
}
impl<D: MatchingDirectory> Clone for MatchingEncoding<D> {
	fn clone(&self) -> Self {
		Self {
			directory: Arc::clone(&self.directory),
			..*self
		}
	}
}

pub fn bit(index: usize) -> Result<usize> {
	1_usize
		.checked_shl(u32::try_from(index).map_err(|_| Error::Budget("matching bit width"))?)
		.ok_or(Error::Budget("matching bit width"))
}
pub fn reserve<T>(count: usize) -> Result<Vec<T>> {
	let mut v = Vec::new();
	v.try_reserve_exact(count)
		.map_err(|_| Error::Budget("matching allocation"))?;
	Ok(v)
}
pub fn admit(bytes: usize, policy: NumericalPolicy) -> Result<()> {
	if bytes > policy.max_bytes || isize::try_from(bytes).is_err() {
		Err(Error::Budget("matching storage"))
	} else {
		Ok(())
	}
}
/// One coloured matrix entry: its colour, source column, destination row and value.
type ColoredEdge = (usize, usize, usize, Complex64);
/// Freeze every entry's record once and close each colour's open paths with
/// completion columns.
fn complete(
	entries: &[(usize, usize, Complex64)],
	colors: &[usize],
	beta: f64,
) -> Result<Vec<FrozenMatchingRecord>> {
	let mut edges: Vec<ColoredEdge> = reserve(entries.len())?;
	let mut destinations = reserve(entries.len())?;
	for (&(row, col, value), &color) in entries.iter().zip(colors) {
		edges.push((color, col, row, value));
		destinations.push((color, row));
	}
	edges.sort_unstable_by_key(|&(color, source, ..)| (color, source));
	destinations.sort_unstable();
	// A path starts at each source that no entry of its colour maps to.
	let starts = || {
		edges
			.iter()
			.filter(|&&(color, source, ..)| destinations.binary_search(&(color, source)).is_err())
	};
	let mut records = reserve(
		edges
			.len()
			.checked_add(starts().count())
			.ok_or(Error::Budget("matching completion"))?,
	)?;
	for &(color, source, destination, value) in &edges {
		let theta = value.norm().div(beta).clamp(0.0, 1.0).acos().mul(2.0);
		records.push(FrozenMatchingRecord::edge(
			color,
			source,
			destination,
			theta,
			value.arg(),
		)?);
	}
	for &(color, start, destination, _) in starts() {
		let mut terminal = destination;
		while let Ok(position) =
			edges.binary_search_by_key(&(color, terminal), |&(color, source, ..)| (color, source))
		{
			terminal = edges
				.get(position)
				.ok_or(Error::Encoding("matching path"))?
				.2;
		}
		records.push(FrozenMatchingRecord::completion(color, terminal, start));
	}
	Ok(records)
}
type ColoredEntries = (Vec<(usize, usize, Complex64)>, Vec<usize>, usize, f64, u64);
fn color_entries(matrix: &SparseMatrix) -> Result<ColoredEntries> {
	let mut entries = reserve(matrix.nnz())?;
	entries.extend(matrix.entries());
	entries.sort_unstable_by_key(|&(r, c, _)| (r, c));
	let mut colors = reserve(entries.len())?;
	let mut num_matchings = 0_usize;
	let mut beta = 0.0_f64;
	let mut identity = 0xcbf2_9ce4_8422_2325_u64;
	for component in [
		u64::try_from(matrix.rows()).map_err(|_| Error::Budget("source identity"))?,
		u64::try_from(matrix.cols()).map_err(|_| Error::Budget("source identity"))?,
	] {
		identity = crate::owned_replay::fingerprint_word(identity, component);
	}
	for (position, &(row, col, value)) in entries.iter().enumerate() {
		let magnitude = value.norm();
		if !magnitude.is_finite() {
			return Err(Error::NonFinite);
		}
		beta = beta.max(magnitude);
		for component in [
			u64::try_from(row).map_err(|_| Error::Budget("source identity"))?,
			u64::try_from(col).map_err(|_| Error::Budget("source identity"))?,
			value.re.to_bits(),
			value.im.to_bits(),
		] {
			identity = crate::owned_replay::fingerprint_word(identity, component);
		}
		let color = (0..num_matchings)
			.find(|&candidate| {
				!entries
					.iter()
					.zip(&colors)
					.take(position)
					.any(|(&(r, c, _), &assigned)| assigned == candidate && (r == row || c == col))
			})
			.unwrap_or(num_matchings);
		if color == num_matchings {
			num_matchings = num_matchings
				.checked_add(1)
				.ok_or(Error::Budget("matching colors"))?;
		}
		colors.push(color);
	}
	Ok((entries, colors, num_matchings, beta, identity))
}
impl MatchingEncoding {
	/// Conservative peak construction allowance of [`Self::from_sparse`],
	/// independent of the padded dimension.
	/// # Errors
	/// Rejects accounting overflow.
	pub fn construction_peak_bytes(matrix: &SparseMatrix) -> Result<usize> {
		// Per entry: the entry, its colour, both sort keys, at most two records
		// and their index. Then the fixed owners and the digest's scratch.
		matrix
			.nnz()
			.checked_mul(512)
			.and_then(|b| b.checked_add(2048))
			.ok_or(Error::Budget("matching plan size"))
	}
	/// Greedily color canonical row-major edges and complete each partial permutation.
	/// Colors are deterministic and bounded by maximum row degree + maximum
	/// column degree - 1. K is the next power of two; absent colors are zero blocks.
	/// Zero matrices use K=beta=alpha=1 and a flag rotation with zero success block.
	///
	/// Each frozen record is built once, into a whole-shard [`ShardDirectory`].
	/// The policy bounds storage only; lookups, work and gates are uncapped.
	///
	/// # Errors
	/// Rejects dimension/normalization overflow, nonfinite magnitudes, storage budgets and allocation failure.
	pub fn from_sparse(matrix: &SparseMatrix, policy: NumericalPolicy) -> Result<Self> {
		let n = matrix
			.rows()
			.max(matrix.cols())
			.checked_next_power_of_two()
			.ok_or(Error::Budget("matching system dimension"))?;
		let system_qubits =
			usize::try_from(n.ilog2()).map_err(|_| Error::Budget("matching width"))?;
		admit(Self::construction_peak_bytes(matrix)?, policy)?;
		let (entries, colors, num_matchings, mut beta, source_identity) = color_entries(matrix)?;
		let num_colors = num_matchings
			.max(1)
			.checked_next_power_of_two()
			.ok_or(Error::Budget("matching padded colors"))?;
		if beta == 0.0 {
			beta = 1.0;
		}
		let records = complete(&entries, &colors, beta)?;
		drop((entries, colors));
		let mut coverage = RecordCoverage::default();
		for record in &records {
			coverage.add(record)?;
		}
		let header = MatchingHeader {
			rows: matrix.rows(),
			cols: matrix.cols(),
			system_qubits,
			color_qubits: usize::try_from(num_colors.ilog2())
				.map_err(|_| Error::Budget("matching color width"))?,
			num_colors,
			beta,
			alpha: beta
				.mul(f64::from(u32::try_from(num_colors).map_err(|_| {
					Error::Budget("matching normalization colors")
				})?)),
			source_identity,
			record_count: coverage.count,
			record_digest: coverage.digest,
		};
		let shard =
			MatchingShard::from_parts(header, CyclicPartition::new(0, 1)?, records, policy)?;
		Self::new(
			ShardDirectory::new(shard)?,
			ReplayLimits {
				max_bytes: policy.max_bytes,
				max_queries: usize::MAX,
				max_work: usize::MAX,
				max_gates: usize::MAX,
			},
		)
	}
}
impl<D: MatchingDirectory> MatchingEncoding<D> {
	/// Admit a directory: hold its records to its header, check its lookups and
	/// cycle leaders, and count one replay. No gate is emitted before every
	/// check has passed.
	/// # Errors
	/// Rejects a directory that contradicts its header or itself, and each limit.
	pub fn new(directory: D, limits: ReplayLimits) -> Result<Self> {
		let header = directory.header();
		// The two reference counts sit beside the shared directory.
		let retained_bytes = directory
			.retained_bytes()?
			.checked_add(size_of::<Self>())
			.and_then(|n| n.checked_add(size_of::<[usize; 2]>()))
			.ok_or(Error::Budget("matching replay bytes"))?;
		let statistics = matching_directory::admit(&directory, header, retained_bytes, limits)?;
		Ok(Self {
			directory: Arc::new(directory),
			header,
			normalization: Normalization::new(header.alpha)?,
			limits,
			statistics,
		})
	}
	/// The admitted scalar facts, from which the descriptor is derived.
	#[must_use]
	pub const fn header(&self) -> MatchingHeader {
		self.header
	}
	/// The admitted directory.
	#[must_use]
	pub fn directory(&self) -> &D {
		&self.directory
	}
	/// Modeled cost of admission plus one replay.
	#[must_use]
	pub const fn statistics(&self) -> ReplayStatistics {
		self.statistics
	}
	/// Logical output dimension.
	#[must_use]
	pub const fn rows(&self) -> usize {
		self.header.rows
	}
	/// Logical input dimension.
	#[must_use]
	pub const fn cols(&self) -> usize {
		self.header.cols
	}
	/// Total physical oracle width.
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.header
			.system_qubits
			.saturating_add(self.header.color_qubits)
			.saturating_add(1)
	}
	/// System register width.
	#[must_use]
	pub const fn system_qubits(&self) -> usize {
		self.header.system_qubits
	}
	/// Color register width.
	#[must_use]
	pub const fn color_qubits(&self) -> usize {
		self.header.color_qubits
	}
	/// Padded number of colors, including zero dummy colors.
	#[must_use]
	pub const fn num_colors(&self) -> usize {
		self.header.num_colors
	}
	/// Entry magnitude normalization.
	#[must_use]
	pub const fn beta(&self) -> f64 {
		self.header.beta
	}
	/// Physical normalization K beta.
	#[must_use]
	pub const fn normalization(&self) -> Normalization {
		self.normalization
	}
	/// Deterministic noncryptographic FNV identity of dimensions and canonical coefficient bits.
	#[must_use]
	pub const fn source_identity(&self) -> u64 {
		self.header.source_identity
	}
	/// Numerical construction provenance, without an exact error certificate.
	#[must_use]
	pub const fn error_metadata(&self) -> MatchingErrorMetadata {
		MatchingErrorMetadata {
			binary64_parameters: true,
			gate_construction_premise: true,
		}
	}
	/// Build a bounded conventional projected encoding from the lazy replay.
	///
	/// # Errors
	/// Rejects circuit storage, compact interface admission and oracle construction failures.
	pub fn projected_encoding(&self, policy: NumericalPolicy) -> Result<ProjectedEncoding> {
		let dimension = bit(self.num_qubits())?;
		let system_mask = bit(self.system_qubits())?
			.checked_sub(1)
			.and_then(|mask| mask.checked_mul(2))
			.ok_or(Error::Budget("matching system mask"))?;
		let mask = dimension
			.checked_sub(1)
			.ok_or(Error::Budget("matching projection mask"))?
			& !system_mask;
		EncodingBuilder::new().oracle(self.replay_oracle(policy)?)
            .left(LogicalSpace::<Left>::constrained_range(dimension,mask,0,0..self.rows(),policy)?)
            .right(LogicalSpace::<Right>::constrained_range(dimension,mask,0,0..self.cols(),policy)?)
            .normalization(self.normalization().get())?.policy(policy)
            .unitarity_assumption(ExplicitUnitaryPremise::new("Sparse matching oracle composes controlled H, Ry, phase and X gates with completed permutation cycles; floating gate parameters are not an exact-symbolic certificate")?).build()
	}
	/// Apply the whole matching unitary directly, as a budgeted scalar reference.
	/// This includes both flag sectors and dummy colors; it is never a solver fallback.
	///
	/// The kernel reads each record's column and never emits a gate, so it
	/// verifies the gate stream independently (ADR-0002).
	///
	/// # Errors
	/// Rejects shape, storage, allocation, directory failures and nonfinite state/amplitudes.
	pub fn apply_reference(
		&self,
		state: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		let dimension = bit(self.num_qubits())?;
		if state.len() != dimension {
			return Err(Error::Encoding("matching reference state dimension"));
		}
		admit(
			dimension
				.checked_mul(size_of::<Complex64>())
				.and_then(|b| b.checked_mul(2))
				.and_then(|b| b.checked_add(self.statistics.retained_bytes))
				.ok_or(Error::Budget("matching reference state"))?,
			policy,
		)?;
		check_finite(state)?;
		let mut output = reserve(dimension)?;
		output.resize(dimension, Complex64::new(0.0, 0.0));
		self.hadamard_colors(state)?;
		for color in 0..self.num_colors() {
			self.apply_color(color, state, &mut output, adjoint)?;
		}
		state.copy_from_slice(&output);
		self.hadamard_colors(state)?;
		check_finite(state)
	}
	/// Rotate each source's flag pair and move it to its destination, or undo both.
	fn apply_color(
		&self,
		color: usize,
		input: &[Complex64],
		output: &mut [Complex64],
		adjoint: bool,
	) -> Result<()> {
		let dimension = bit(self.system_qubits())?;
		let base = color
			.checked_mul(dimension)
			.ok_or(Error::Budget("matching reference offset"))?;
		for source in 0..dimension {
			let column = self
				.directory
				.forward(color, source)?
				.unwrap_or_else(|| FrozenMatchingRecord::completion(color, source, source))
				.column();
			let (from, to) = if adjoint {
				(column.destination, source)
			} else {
				(source, column.destination)
			};
			let [success, failure] = flag_pair(base, from)?;
			let (a, b) = (
				*input
					.get(success)
					.ok_or(Error::Encoding("matching reference flag"))?,
				*input
					.get(failure)
					.ok_or(Error::Encoding("matching reference flag"))?,
			);
			let (sine, cosine) = (column.sine, column.cosine);
			let (a, b) = if adjoint {
				let a = a.mul(column.phase.conj());
				(
					a.mul(cosine).add(b.mul(sine)),
					b.mul(cosine).sub(a.mul(sine)),
				)
			} else {
				(
					a.mul(cosine).sub(b.mul(sine)).mul(column.phase),
					a.mul(sine).add(b.mul(cosine)),
				)
			};
			let [success, failure] = flag_pair(base, to)?;
			*output
				.get_mut(success)
				.ok_or(Error::Encoding("matching reference output"))? = a;
			*output
				.get_mut(failure)
				.ok_or(Error::Encoding("matching reference output"))? = b;
		}
		Ok(())
	}
	fn hadamard_colors(&self, state: &mut [Complex64]) -> Result<()> {
		let width = self
			.system_qubits()
			.checked_add(1)
			.ok_or(Error::Budget("matching color offset"))?;
		for color_bit in 0..self.color_qubits() {
			let mask = bit(width
				.checked_add(color_bit)
				.ok_or(Error::Budget("matching color bit"))?)?;
			for index in 0..state.len() {
				if index & mask != 0 {
					continue;
				}
				let other = index | mask;
				let a = *state
					.get(index)
					.ok_or(Error::Encoding("matching H state"))?;
				let b = *state
					.get(other)
					.ok_or(Error::Encoding("matching H state"))?;
				*state
					.get_mut(index)
					.ok_or(Error::Encoding("matching H state"))? =
					a.add(b).mul(std::f64::consts::FRAC_1_SQRT_2);
				*state
					.get_mut(other)
					.ok_or(Error::Encoding("matching H state"))? =
					a.sub(b).mul(std::f64::consts::FRAC_1_SQRT_2);
			}
		}
		Ok(())
	}
}
impl<D: MatchingDirectory> ReplayEncoding for MatchingEncoding<D> {
	fn descriptor(&self) -> Result<EncodingDescriptor> {
		EncodingDescriptor::from_matching_header(self.header)
	}
	fn retained_bytes(&self) -> Result<usize> {
		Ok(self.statistics.retained_bytes)
	}
	/// The inherent direct kernel, independent of the gate stream.
	fn apply_reference(
		&self,
		block: &mut [Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> Result<()> {
		self.apply_reference(block, adjoint, policy)
	}
	fn visit_replay(
		&self,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<()> {
		matching_directory::visit(
			self.directory.as_ref(),
			self.header,
			adjoint,
			self.limits,
			visitor,
		)
	}
}
fn check_finite(state: &[Complex64]) -> Result<()> {
	if state.iter().all(|z| z.re.is_finite() && z.im.is_finite()) {
		Ok(())
	} else {
		Err(Error::NonFinite)
	}
}
/// The success and failure amplitudes of one system state in one colour block.
fn flag_pair(base: usize, system: usize) -> Result<[usize; 2]> {
	let success = base
		.checked_add(system)
		.and_then(|n| n.checked_mul(2))
		.ok_or(Error::Budget("matching reference offset"))?;
	let failure = success
		.checked_add(1)
		.ok_or(Error::Budget("matching reference offset"))?;
	Ok([success, failure])
}
