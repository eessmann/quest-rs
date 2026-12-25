use super::{GateDecomposition, GateRecipe, RecipeLimits};
use crate::{BoundGate, Error, GateAction, Result, language::GateKind};
use std::sync::{
	Arc,
	atomic::{AtomicUsize, Ordering},
};

/// Exact identity of a resolved action, independent of its wires and controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GateRecipeKey {
	kind: GateKind,
	bits: [u64; 3],
}

impl GateRecipeKey {
	/// Pass the action after resolving parameters and applying any adjoint.
	/// # Errors
	/// Rejects non-finite angles before any lookup, even if the library is full.
	pub fn new(action: &GateAction) -> Result<Self> {
		GateRecipe::validate(action)?;
		let mut bits = [0; 3];
		let kind = match action {
			GateAction::GlobalPhase(x) => {
				bits[0] = x.to_bits();
				GateKind::GlobalPhase
			}
			GateAction::Gate(gate) => {
				for (slot, angle) in bits.iter_mut().zip(gate.parameters()) {
					*slot = angle.to_bits();
				}
				gate.kind()
			}
		};
		Ok(Self { kind, bits })
	}

	/// Lower this key into an independent, owner-private allocation.
	/// # Errors
	/// Rejects an invalid action or failed allocation.
	pub fn decompose(self) -> Result<GateDecomposition> {
		self.lower(None)
	}

	fn lower(self, storage: Option<GateRecipeStorage>) -> Result<GateDecomposition> {
		let angles = self.bits.map(f64::from_bits);
		let action = if self.kind == GateKind::GlobalPhase {
			GateAction::GlobalPhase(angles[0])
		} else {
			let parameters = angles
				.get(..self.kind.definition().parameter_count)
				.ok_or(Error::Unsupported("gate parameter capacity"))?;
			GateAction::Gate(BoundGate::from_kind(self.kind, parameters)?)
		};
		GateDecomposition::lower(action, storage)
	}
}

type Entry = (GateRecipeKey, GateDecomposition);
const ENTRY_BYTES: usize = size_of::<Entry>() + GateDecomposition::ALLOCATION_BYTES;

/// A live, read-only count of the storage from one library. Cloning this
/// observer keeps only the counter alive, never the index or any recipe.
#[derive(Debug, Clone)]
pub struct GateRecipeStorage(Arc<AtomicUsize>);

impl GateRecipeStorage {
	/// The counter and its two reference counts. This is all that remains
	/// when the library and every decomposition have dropped.
	pub const ALLOCATION_BYTES: usize = size_of::<([usize; 2], AtomicUsize)>();

	fn new() -> Result<Self> {
		Arc::try_new(AtomicUsize::new(Self::ALLOCATION_BYTES))
			.map(Self)
			.map_err(|_| Error::Budget("gate library counter allocation"))
	}

	/// Modeled heap bytes for the counter, index capacity and all live
	/// shared decompositions. Count this once per library, including after
	/// the library drops. The final observer releases the counter.
	#[must_use]
	pub fn retained_bytes(&self) -> usize {
		self.0.load(Ordering::Relaxed)
	}

	// Insertion admits the entire peak before charging. Each allocation
	// releases exactly once. This number publishes no other memory.
	pub(super) fn charge(&self, bytes: usize) {
		self.0.fetch_add(bytes, Ordering::Relaxed);
	}

	pub(super) fn release(&self, bytes: usize) {
		self.0.fetch_sub(bytes, Ordering::Relaxed);
	}
}

/// An index of immutable decompositions shared across preparations.
#[derive(Debug, Default)]
pub struct GateRecipeLibrary {
	limits: RecipeLimits,
	entries: Vec<Entry>,
	storage: Option<GateRecipeStorage>,
	growth_work: usize,
}

impl GateRecipeLibrary {
	/// Start empty. The profile limit caps the number of distinct actions.
	/// Storage includes temporary overlap when growing the sorted index.
	/// Growth work counts one bounded decomposition per insertion and one
	/// unit per index entry moved, including copies to a larger allocation.
	/// Searches always remain available and take logarithmic time, even
	/// after growth stops. Inserting near the front can take linear time.
	#[must_use]
	pub const fn new(limits: RecipeLimits) -> Self {
		Self {
			limits,
			entries: Vec::new(),
			storage: None,
			growth_work: 0,
		}
	}

	#[must_use]
	pub const fn len(&self) -> usize {
		self.entries.len()
	}

	#[must_use]
	pub const fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	/// The live charge for this library. Empty libraries allocate nothing.
	#[must_use]
	pub fn retained_bytes(&self) -> usize {
		self.storage
			.as_ref()
			.map_or(0, GateRecipeStorage::retained_bytes)
	}

	/// Observe the live charge even after dropping the library. Available
	/// from the first successful insertion onward.
	#[must_use]
	pub fn storage(&self) -> Option<GateRecipeStorage> {
		self.storage.clone()
	}

	/// Return a handle to the decomposition, publishing it on first use.
	/// A full library returns `Ok(None)` on a miss. The owner can admit one
	/// private allocation per distinct key with [`GateRecipeKey::decompose`].
	/// # Errors
	/// Rejects a failed allocation.
	pub fn get_or_insert(&mut self, key: GateRecipeKey) -> Result<Option<GateDecomposition>> {
		let index = match self.entries.binary_search_by_key(&key, |entry| entry.0) {
			Ok(index) => return Ok(self.entries.get(index).map(|entry| entry.1.clone())),
			Err(index) => index,
		};
		let max_entries = self.limits.profiles().min(
			self.limits
				.storage_bytes()
				.saturating_sub(GateRecipeStorage::ALLOCATION_BYTES)
				/ ENTRY_BYTES,
		);
		if self.len() >= max_entries {
			return Ok(None);
		}
		let capacity = self.entries.capacity();
		let growing = self.len() == capacity;
		let copied = if growing { self.len() } else { 0 };
		let work = self
			.len()
			.checked_sub(index)
			.and_then(|n| n.checked_add(copied))
			.and_then(|n| n.checked_add(1))
			.and_then(|n| n.checked_add(self.growth_work))
			.ok_or(Error::Budget("gate library work"))?;
		if work > self.limits.work() {
			return Ok(None);
		}
		let target = if growing {
			// Grow geometrically. Take the final capacity before the old index
			// and its payloads could occupy more than half the byte allowance.
			let doubled = capacity
				.checked_mul(2)
				.ok_or(Error::Budget("gate index"))?
				.max(1);
			if doubled >= max_entries.div_ceil(2) {
				max_entries
			} else {
				doubled
			}
		} else {
			capacity
		};
		let index_bytes = target
			.checked_mul(size_of::<Entry>())
			.ok_or(Error::Budget("gate index"))?;
		let retained = self
			.len()
			.checked_add(1)
			.and_then(|n| n.checked_mul(GateDecomposition::ALLOCATION_BYTES))
			.and_then(|n| n.checked_add(index_bytes))
			.and_then(|n| n.checked_add(GateRecipeStorage::ALLOCATION_BYTES))
			.ok_or(Error::Budget("gate library storage"))?;
		let peak = if growing {
			retained
				.checked_add(std::mem::size_of_val(self.entries.as_slice()))
				.ok_or(Error::Budget("gate library storage"))?
		} else {
			retained
		};
		if peak > self.limits.storage_bytes() {
			return Ok(None);
		}
		let storage = match &self.storage {
			Some(storage) => storage.clone(),
			None => GateRecipeStorage::new()?,
		};
		let decomposition = key.lower(Some(storage.clone()))?;
		if growing {
			let mut entries = Vec::new();
			entries
				.try_reserve_exact(target)
				.map_err(|_| Error::Budget("gate index allocation"))?;
			if entries.capacity() > target {
				return Err(Error::Budget("gate index capacity"));
			}
			let previous = std::mem::size_of_val(self.entries.as_slice());
			storage.charge(index_bytes);
			entries.append(&mut self.entries);
			self.entries = entries;
			storage.release(previous);
		}
		self.entries.insert(index, (key, decomposition.clone()));
		debug_assert_eq!(storage.retained_bytes(), retained);
		self.storage = Some(storage);
		self.growth_work = work;
		Ok(Some(decomposition))
	}
}

impl Drop for GateRecipeLibrary {
	fn drop(&mut self) {
		if let Some(storage) = &self.storage {
			let index = self.entries.capacity().saturating_mul(size_of::<Entry>());
			drop(std::mem::take(&mut self.entries));
			storage.release(index);
		}
	}
}
