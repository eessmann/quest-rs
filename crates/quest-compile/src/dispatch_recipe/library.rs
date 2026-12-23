use super::{GateDecomposition, GateRecipe, RecipeLimits};
use crate::{BoundGate, Error, GateAction, Result, language::GateKind};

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
		let angles = self.bits.map(f64::from_bits);
		let action = if self.kind == GateKind::GlobalPhase {
			GateAction::GlobalPhase(angles[0])
		} else {
			let parameters = angles
				.get(..self.kind.definition().parameter_count)
				.ok_or(Error::Unsupported("gate parameter capacity"))?;
			GateAction::Gate(BoundGate::from_kind(self.kind, parameters)?)
		};
		GateDecomposition::lower(action)
	}
}

type Entry = (GateRecipeKey, GateDecomposition);
const ENTRY_BYTES: usize = size_of::<Entry>() + GateDecomposition::ALLOCATION_BYTES;

/// An index of immutable decompositions shared across preparations.
#[derive(Debug, Default)]
pub struct GateRecipeLibrary {
	limits: RecipeLimits,
	entries: Vec<Entry>,
	retained_bytes: usize,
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
			retained_bytes: 0,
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

	/// Heap bytes for the index capacity and all distinct decompositions.
	/// Dropping the library frees the index. For each distinct decomposition
	/// that outlives it, keep counting [`GateDecomposition::ALLOCATION_BYTES`]
	/// until its final handle drops.
	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.retained_bytes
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
		let max_entries = self
			.limits
			.profiles()
			.min(self.limits.storage_bytes() / ENTRY_BYTES);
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
		let decomposition = key.decompose()?;
		if growing {
			let mut entries = Vec::new();
			entries
				.try_reserve_exact(target)
				.map_err(|_| Error::Budget("gate index allocation"))?;
			if entries.capacity() > target {
				return Err(Error::Budget("gate index capacity"));
			}
			entries.append(&mut self.entries);
			self.entries = entries;
		}
		self.entries.insert(index, (key, decomposition.clone()));
		self.retained_bytes = retained;
		self.growth_work = work;
		Ok(Some(decomposition))
	}
}
