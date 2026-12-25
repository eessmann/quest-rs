use crate::{Error, NumericalOperator, Result};
use num_complex::Complex64;
use quest_language::matrix::MatrixStorage;
use std::{cmp::Ordering, collections::BTreeMap};

/// Sealed, process-local identity for a signed descriptor or a physical native pair.
///
/// Retains the backing `MatrixStorage` (`Arc`) so heap address reuse cannot collide
/// while the key is live. Neither `Copy`, `Ord`, raw addresses, nor serde are exposed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixKey {
	storage: MatrixStorage,
	evidence: [u64; 3],
	controls: usize,
	active: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OrderedKey(MatrixKey);

impl Ord for OrderedKey {
	fn cmp(&self, other: &Self) -> Ordering {
		self.0
			.storage
			.cmp(&other.0.storage)
			.then_with(|| self.0.evidence.cmp(&other.0.evidence))
			.then_with(|| self.0.controls.cmp(&other.0.controls))
			.then_with(|| self.0.active.cmp(&other.0.active))
	}
}

impl PartialOrd for OrderedKey {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}

/// Process-local deduplication table keyed by `MatrixRecipe` profile or pair,
/// preserving deterministic first-request insertion order.
#[derive(Debug)]
pub struct MatrixTable<V> {
	entries: Vec<(MatrixKey, V)>,
	index: BTreeMap<OrderedKey, usize>,
}

impl<V> Default for MatrixTable<V> {
	fn default() -> Self {
		Self::new()
	}
}

impl<V> MatrixTable<V> {
	#[must_use]
	pub const fn new() -> Self {
		Self {
			entries: Vec::new(),
			index: BTreeMap::new(),
		}
	}

	/// Conservative amortized entry overhead for lookup-node and slot accounting.
	#[must_use]
	pub const fn entry_bytes() -> usize {
		const { 2 * size_of::<MatrixKey>() + size_of::<usize>() + 128 }
	}

	#[must_use]
	pub const fn len(&self) -> usize {
		self.entries.len()
	}

	#[must_use]
	pub const fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	#[must_use]
	pub fn get_profile(&self, recipe: MatrixRecipe<'_>) -> Option<&V> {
		let key = OrderedKey(recipe.profile_key());
		let &position = self.index.get(&key)?;
		self.entries.get(position).map(|(_, value)| value)
	}

	#[must_use]
	pub fn get_pair(&self, recipe: MatrixRecipe<'_>) -> Option<&V> {
		let key = OrderedKey(recipe.pair_key());
		let &position = self.index.get(&key)?;
		self.entries.get(position).map(|(_, value)| value)
	}

	#[must_use]
	pub fn contains_profile(&self, recipe: MatrixRecipe<'_>) -> bool {
		self.index.contains_key(&OrderedKey(recipe.profile_key()))
	}

	#[must_use]
	pub fn contains_pair(&self, recipe: MatrixRecipe<'_>) -> bool {
		self.index.contains_key(&OrderedKey(recipe.pair_key()))
	}

	/// Insert a profile-keyed entry in deterministic first-request order.
	/// # Errors
	/// Rejects allocation failure.
	pub fn insert_profile(&mut self, recipe: MatrixRecipe<'_>, value: V) -> Result<()> {
		self.insert_key(recipe.profile_key(), value)
	}

	/// Insert a pair-keyed entry in deterministic first-request order.
	/// # Errors
	/// Rejects allocation failure.
	pub fn insert_pair(&mut self, recipe: MatrixRecipe<'_>, value: V) -> Result<()> {
		self.insert_key(recipe.pair_key(), value)
	}

	fn insert_key(&mut self, key: MatrixKey, value: V) -> Result<()> {
		let ordered = OrderedKey(key.clone());
		if let Some(&position) = self.index.get(&ordered) {
			if let Some((_, existing)) = self.entries.get_mut(position) {
				*existing = value;
			}
			return Ok(());
		}
		self.entries
			.try_reserve(1)
			.map_err(|_| Error::StorageLimit)?;
		let position = self.entries.len();
		self.entries.push((key, value));
		self.index.insert(ordered, position);
		Ok(())
	}

	/// Iterate over stored values in deterministic first-request insertion order.
	pub fn values(&self) -> impl ExactSizeIterator<Item = &V> {
		self.entries.iter().map(|(_, value)| value)
	}
}

/// The facade's exact signed-control embedding and two native matrix variants.
#[derive(Debug, Clone, Copy)]
pub struct MatrixRecipe<'a> {
	source: &'a NumericalOperator,
	controls: &'a [bool],
	dimension: usize,
	active: usize,
}
impl<'a> MatrixRecipe<'a> {
	/// # Errors
	/// Rejects dimensions that cannot be represented or sized.
	pub fn new(source: &'a NumericalOperator, controls: &'a [bool]) -> Result<Self> {
		let factor = 1usize
			.checked_shl(u32::try_from(controls.len()).map_err(|_| Error::MatrixDimension)?)
			.ok_or(Error::MatrixDimension)?;
		let dimension = source
			.dimension()
			.checked_mul(factor)
			.ok_or(Error::MatrixDimension)?
			.max(2);
		// The native bridge represents dimensions and indices with signed 64-bit integers.
		i64::try_from(dimension).map_err(|_| Error::MatrixDimension)?;
		let active = controls
			.iter()
			.enumerate()
			.fold(0usize, |mask, (bit, enabled)| {
				mask | (usize::from(*enabled) << bit)
			});
		Ok(Self {
			source,
			controls,
			dimension,
			active,
		})
	}
	#[must_use]
	pub const fn dimension(self) -> usize {
		self.dimension
	}
	#[must_use]
	pub const fn width(self) -> u32 {
		self.dimension.ilog2()
	}
	#[must_use]
	pub const fn is_diagonal(self) -> bool {
		self.source.is_diagonal()
	}
	/// Native dense control dispatch is authorized only by this operator's evidence.
	#[must_use]
	pub const fn uses_native_controls(self) -> bool {
		self.source.unitary_evidence().is_some() && !self.source.is_diagonal()
	}
	#[must_use]
	pub fn native_dimension(self) -> usize {
		if self.uses_native_controls() {
			self.source.dimension()
		} else {
			self.dimension
		}
	}
	#[must_use]
	pub const fn native_variant_count(self) -> usize {
		2
	}
	#[must_use]
	pub const fn native_apply_calls(self, density: bool) -> usize {
		if density && !self.uses_native_controls() {
			2
		} else {
			1
		}
	}
	#[must_use]
	pub const fn signed_profile(self) -> &'a [bool] {
		self.controls
	}
	/// Retained storage, exact evidence and the entire ordered control profile.
	/// The checked dimension guarantees that all signed states fit in `active`.
	#[must_use]
	pub fn profile_key(self) -> MatrixKey {
		MatrixKey {
			storage: self.source.storage(),
			evidence: self.source.evidence_identity(),
			controls: self.controls.len(),
			active: self.active,
		}
	}
	/// Only a dense unitary with individual evidence receives its controls
	/// separately at dispatch. Every embedding keeps its signed profile.
	#[must_use]
	pub fn pair_key(self) -> MatrixKey {
		let mut key = self.profile_key();
		if self.uses_native_controls() {
			key.controls = 0;
			key.active = 0;
		}
		key
	}
	/// Bytes of native forward and adjoint entries, excluding padding and GPU mirrors.
	/// # Errors
	/// Rejects byte-count overflow.
	pub fn payload_bytes(self) -> Result<usize> {
		let entries = if self.is_diagonal() {
			self.native_dimension()
		} else {
			self.native_dimension()
				.checked_mul(self.native_dimension())
				.ok_or(Error::Budget("matrix payload overflow"))?
		};
		entries
			.checked_mul(size_of::<Complex64>())
			.and_then(|n| n.checked_mul(2))
			.ok_or(Error::Budget("matrix payload overflow"))
	}
	/// Forward entry of the complete logical signed-control operator.
	#[must_use]
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "source matrix admission guarantees a nonzero dimension"
	)]
	pub fn value(self, row: usize, col: usize) -> Complex64 {
		let local = self.source.dimension();
		if local == 1 && self.controls.is_empty() {
			if row == col {
				self.source.view()[(0, 0)]
			} else {
				Complex64::new(0.0, 0.0)
			}
		} else if row / local == self.active && col / local == self.active {
			self.source.view()[(row % local, col % local)]
		} else if row == col {
			Complex64::new(1.0, 0.0)
		} else {
			Complex64::new(0.0, 0.0)
		}
	}
	/// Adjoint entry of the complete logical signed-control operator.
	#[must_use]
	pub fn adjoint_value(self, row: usize, col: usize) -> Complex64 {
		self.value(col, row).conj()
	}
}
