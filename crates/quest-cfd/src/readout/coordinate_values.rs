//! Values read one coordinate at a time: amplitude recipes and coordinate observables.
//!
//! Both are indexed over their source's own coordinates. A consumer that reads them against a
//! history maps each history index through the history's temporal layout first, so neither knows
//! about slabs or temporal nodes. Each declares what one read costs and carries an identity
//! derived from its data (ADR-0012). Consumers admit those declarations on the call that receives
//! the recipe or observable, and trust them: a wrong declaration misbudgets a classical query.
use crate::{CfdError, readout::probability_observation::DiagonalRange};
use quest_numerics::Complex64;
use std::num::NonZeroU64;

/// What reading one coordinate costs. Construction work is admitted by the constructor instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct QueryCosts {
	/// Payload held between queries, including borrowed data that the declaration charges.
	pub retained_bytes: usize,
	/// Temporary payload of one query.
	pub query_bytes: usize,
	/// Conservative elementary operations of one query.
	pub query_work: usize,
}
impl QueryCosts {
	/// The payload that is live during one query.
	pub(crate) fn live_bytes(self) -> Result<usize, CfdError> {
		self.retained_bytes
			.checked_add(self.query_bytes)
			.ok_or(CfdError::InvalidInput("declared query storage overflow"))
	}
}

/// One step of 64-bit FNV-1a over a word's little-endian bytes.
pub(crate) const fn fnv1a(mut hash: u64, word: u64) -> u64 {
	let mut shift = 0;
	while shift < u64::BITS {
		hash = (hash ^ ((word >> shift) & 0xff)).wrapping_mul(0x0000_0100_0000_01b3);
		shift = shift.wrapping_add(8);
	}
	hash
}
/// Where every 64-bit FNV-1a hash starts.
pub(crate) const FNV1A_START: u64 = 0xcbf2_9ce4_8422_2325;
/// A count as a hashed or common-input word.
#[allow(
	clippy::as_conversions,
	reason = "Every supported target's usize fits in 64 bits"
)]
pub(crate) const fn count_word(count: usize) -> u64 {
	count as u64
}

/// Which data a recipe or observable reads, derived from that data and never chosen.
///
/// Equal data gives equal identities on every rank and in every run. Two different sets of data
/// can collide, as in any 64-bit hash, so an identity detects mistakes and proves nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct DataIdentity(NonZeroU64);
impl DataIdentity {
	/// Start hashing one type's data. The tag separates types whose data are the same numbers.
	pub fn hasher(tag: &str) -> DataIdentityHasher {
		DataIdentityHasher(FNV1A_START).words(tag.bytes().map(u64::from))
	}
	#[must_use]
	pub const fn get(self) -> u64 {
		self.0.get()
	}
}
/// Builds a [`DataIdentity`] with 64-bit FNV-1a.
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct DataIdentityHasher(u64);
impl DataIdentityHasher {
	pub const fn word(self, word: u64) -> Self {
		Self(fnv1a(self.0, word))
	}
	/// Hash a list and its length, so that two adjacent lists cannot trade values.
	pub fn words(self, words: impl IntoIterator<Item = u64>) -> Self {
		let mut count = 0_u64;
		words
			.into_iter()
			.fold(self, |hasher, word| {
				count = count.wrapping_add(1);
				hasher.word(word)
			})
			.word(count)
	}
	/// Hash the identity of data this type borrows.
	pub const fn identity(self, other: DataIdentity) -> Self {
		self.word(other.get())
	}
	/// A zero hash becomes one, so no identity is ever zero.
	#[must_use]
	pub fn finish(self) -> DataIdentity {
		DataIdentity(NonZeroU64::new(self.0).unwrap_or(NonZeroU64::MIN))
	}
}

/// A vector of amplitudes over its own coordinates, read one entry at a time.
///
/// A recipe must be deterministic and must not communicate. Consumers reject its errors and its
/// non-finite amplitudes. A panic aborts a live MPI job, as any panic does (ADR-0003).
pub trait AmplitudeRecipe {
	/// How many coordinates it has.
	fn dimension(&self) -> usize;
	fn costs(&self) -> QueryCosts;
	fn identity(&self) -> DataIdentity;
	/// # Errors
	/// Rejects an index outside the dimension and an amplitude it cannot represent.
	fn amplitude(&self, index: usize) -> Result<Complex64, CfdError>;
}

/// A real value for each coordinate of a state, within a known range. It may select only some
/// coordinates.
///
/// An observable must be deterministic and must not communicate. Consumers reject its errors and
/// any value outside its range. A panic aborts a live MPI job, as any panic does (ADR-0003).
pub trait CoordinateObservable {
	/// How many coordinates it has.
	fn dimension(&self) -> usize;
	/// What [`value`](Self::value) costs, selection included.
	fn costs(&self) -> QueryCosts;
	/// The part of one query's work that decides whether a coordinate is selected.
	///
	/// Sampling charges it to every attempted shot, and the whole query only to selected shots.
	/// Consumers reject an observable whose selection work exceeds its query work.
	fn selection_work(&self) -> usize;
	fn identity(&self) -> DataIdentity;
	/// Encloses every selected value.
	fn range(&self) -> DiagonalRange;
	/// The coordinate's value, or `None` when the coordinate is not selected.
	/// # Errors
	/// Rejects an index outside the dimension and a value it cannot represent.
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError>;
}

const fn outside() -> CfdError {
	CfdError::InvalidInput("coordinate outside the recipe or observable")
}

/// An amplitude recipe's costs, once its dimension is known to be the consumer's.
pub(crate) fn admit_recipe(
	recipe: &(impl AmplitudeRecipe + ?Sized),
	dimension: usize,
) -> Result<QueryCosts, CfdError> {
	if recipe.dimension() == dimension {
		Ok(recipe.costs())
	} else {
		Err(CfdError::InvalidInput("amplitude recipe dimension"))
	}
}

/// What an observable declares, read once on the call that receives it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ObservableDeclaration {
	pub costs: QueryCosts,
	pub selection_work: usize,
	pub identity: DataIdentity,
	pub range: DiagonalRange,
}
impl ObservableDeclaration {
	/// Read the declarations of an observable over the consumer's `dimension` coordinates.
	pub fn admit(
		observable: &(impl CoordinateObservable + ?Sized),
		dimension: usize,
	) -> Result<Self, CfdError> {
		let declared = Self {
			costs: observable.costs(),
			selection_work: observable.selection_work(),
			identity: observable.identity(),
			range: observable.range(),
		};
		if observable.dimension() != dimension {
			return Err(CfdError::InvalidInput("coordinate observable dimension"));
		}
		if declared.costs.query_work == 0 || declared.selection_work > declared.costs.query_work {
			return Err(CfdError::InvalidInput("coordinate observable work"));
		}
		Ok(declared)
	}
	/// The declarations as common input: every rank must pass the same observable.
	#[cfg(feature = "distributed")]
	pub const fn words(&self) -> [u64; 7] {
		[
			self.identity.get(),
			count_word(self.costs.retained_bytes),
			count_word(self.costs.query_bytes),
			count_word(self.costs.query_work),
			count_word(self.selection_work),
			self.range.lower().to_bits(),
			self.range.upper().to_bits(),
		]
	}
	/// Query the observable these declarations came from, holding it to its range.
	pub fn value(
		&self,
		observable: &(impl CoordinateObservable + ?Sized),
		index: usize,
	) -> Result<Option<f64>, CfdError> {
		let value = observable.value(index)?;
		if value.is_some_and(|value| !self.range.contains(value)) {
			return Err(CfdError::InvalidInput(
				"coordinate observable value outside its range",
			));
		}
		Ok(value)
	}
}

/// A stored vector as an amplitude recipe.
#[derive(Clone, Copy, Debug)]
pub struct StoredAmplitudes<'a> {
	values: &'a [Complex64],
	identity: DataIdentity,
}
impl<'a> StoredAmplitudes<'a> {
	/// Borrow a vector, hashing every value once.
	#[must_use]
	pub fn new(values: &'a [Complex64]) -> Self {
		Self {
			values,
			identity: DataIdentity::hasher("stored-amplitudes")
				.words(
					values
						.iter()
						.flat_map(|value| [value.re.to_bits(), value.im.to_bits()]),
				)
				.finish(),
		}
	}
}
impl AmplitudeRecipe for StoredAmplitudes<'_> {
	fn dimension(&self) -> usize {
		self.values.len()
	}
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: size_of_val(self.values).saturating_add(size_of::<Self>()),
			query_bytes: 0,
			query_work: 1,
		}
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn amplitude(&self, index: usize) -> Result<Complex64, CfdError> {
		self.values.get(index).copied().ok_or_else(outside)
	}
}

/// One at a single coordinate and zero at every other: that coordinate's population.
#[derive(Clone, Copy, Debug)]
pub struct BasisIndicator {
	dimension: usize,
	coordinate: usize,
	range: DiagonalRange,
	identity: DataIdentity,
}
impl BasisIndicator {
	/// # Errors
	/// Rejects a coordinate outside the dimension.
	pub fn new(dimension: usize, coordinate: usize) -> Result<Self, CfdError> {
		if coordinate >= dimension {
			return Err(outside());
		}
		Ok(Self {
			dimension,
			coordinate,
			range: DiagonalRange::new(0., 1.)?,
			identity: DataIdentity::hasher("basis-indicator")
				.word(count_word(dimension))
				.word(count_word(coordinate))
				.finish(),
		})
	}
}
impl CoordinateObservable for BasisIndicator {
	fn dimension(&self) -> usize {
		self.dimension
	}
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: size_of::<Self>(),
			query_bytes: 0,
			query_work: 2,
		}
	}
	fn selection_work(&self) -> usize {
		1
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError> {
		if index >= self.dimension {
			return Err(outside());
		}
		Ok(Some(if index == self.coordinate { 1. } else { 0. }))
	}
}

/// One value at every coordinate. The value one reads out the mass of whatever its consumer
/// selects.
#[derive(Clone, Copy, Debug)]
pub struct ConstantObservable {
	dimension: usize,
	value: f64,
	range: DiagonalRange,
	identity: DataIdentity,
}
impl ConstantObservable {
	/// # Errors
	/// Rejects a non-finite value.
	pub fn new(dimension: usize, value: f64) -> Result<Self, CfdError> {
		Ok(Self {
			dimension,
			value,
			range: DiagonalRange::new(value, value)?,
			identity: DataIdentity::hasher("constant-observable")
				.word(count_word(dimension))
				.word(value.to_bits())
				.finish(),
		})
	}
}
impl CoordinateObservable for ConstantObservable {
	fn dimension(&self) -> usize {
		self.dimension
	}
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: size_of::<Self>(),
			query_bytes: 0,
			query_work: 1,
		}
	}
	fn selection_work(&self) -> usize {
		1
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError> {
		if index >= self.dimension {
			return Err(outside());
		}
		Ok(Some(self.value))
	}
}

#[cfg(test)]
mod tests {
	use super::{DataIdentity, DataIdentityHasher};
	#[test]
	fn a_zero_hash_becomes_one() {
		assert_eq!(DataIdentityHasher(0).finish().get(), 1);
		assert_eq!(DataIdentityHasher(1).finish().get(), 1);
		assert_eq!(DataIdentityHasher(7).finish().get(), 7);
		assert_ne!(DataIdentity::hasher("").finish().get(), 0);
	}
}
