//! Owned keys for charging one definition across overlapping publications.
//! Keep every address-based key pinned and the verified owner inaccessible.
use super::{Arc, FiniteHistory, RetainedStorage, SnapshotId, VerifiedRoutineProgram};
use crate::routine::link::Files;
use std::{cmp::Ordering, fmt};

#[derive(Clone)]
enum Allocation {
	Publication(VerifiedRoutineProgram),
	History(Arc<FiniteHistory>),
	Files(Arc<Files>),
	Lineage(SnapshotId),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Identity {
	Publication(SnapshotId),
	History(usize),
	Files(usize),
	Lineage(SnapshotId),
}

#[derive(Clone)]
pub struct DefinitionStorage(Allocation, usize);

impl DefinitionStorage {
	fn identity(&self) -> Identity {
		match &self.0 {
			Allocation::Publication(owner) => Identity::Publication(owner.snapshot()),
			Allocation::History(history) => Identity::History(Arc::as_ptr(history).addr()),
			Allocation::Files(files) => Identity::Files(Arc::as_ptr(files).addr()),
			Allocation::Lineage(id) => Identity::Lineage(*id),
		}
	}

	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.1
	}
}

impl fmt::Debug for DefinitionStorage {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("DefinitionStorage")
			.field("bytes", &self.1)
			.finish_non_exhaustive()
	}
}
impl PartialEq for DefinitionStorage {
	fn eq(&self, other: &Self) -> bool {
		self.identity() == other.identity()
	}
}
impl Eq for DefinitionStorage {}
impl PartialOrd for DefinitionStorage {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}
impl Ord for DefinitionStorage {
	fn cmp(&self, other: &Self) -> Ordering {
		self.identity().cmp(&other.identity())
	}
}

impl RetainedStorage {
	#[doc(hidden)]
	#[must_use]
	pub const fn definition_count(&self) -> usize {
		self.publications
			.len()
			.saturating_add(self.histories.len())
			.saturating_add(self.files.len())
			.saturating_add(self.lineages.len())
	}

	#[doc(hidden)]
	pub fn definitions(&self) -> impl Iterator<Item = DefinitionStorage> {
		let owners = self.publications.values().map(|(owner, bytes)| {
			DefinitionStorage(Allocation::Publication(owner.clone()), *bytes)
		});
		let histories = self.histories.values().map(|(history, bytes)| {
			DefinitionStorage(Allocation::History(history.clone()), *bytes)
		});
		let files = self.files.values().map(|files| {
			DefinitionStorage(Allocation::Files(files.clone()), files.retained_bytes())
		});
		let lineages = self
			.lineages
			.iter()
			.map(|(&id, &bytes)| DefinitionStorage(Allocation::Lineage(id), bytes));
		owners.chain(histories).chain(files).chain(lineages)
	}
}
