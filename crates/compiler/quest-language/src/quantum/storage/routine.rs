//! Include the entire verified capture bank, even unused payloads.
use super::{Arc, Error, FiniteHistory, INDEX_BYTES, Result, RetainedStorage, StagedStorage};
use crate::{QuantumPayload, semantic::CompileLimits, ssa::VerifiedRoutineProgram};
use std::collections::BTreeSet;

impl RetainedStorage {
	pub(crate) fn publication<'a>(
		&mut self,
		owner: &VerifiedRoutineProgram,
		max_matrix_bytes: usize,
		mut limits: CompileLimits,
		lineage: Option<&crate::routine::link::Lineage>,
		histories: impl Iterator<Item = &'a Arc<FiniteHistory>>,
	) -> Result<(usize, CompileLimits)> {
		let mut staged = self.stage();
		let mut bytes = staged.publication(owner, &mut limits)?;
		if !self.lineages.contains_key(&owner.snapshot()) {
			if let Some(lineage) = lineage {
				let count = lineage.index_entries().map_err(|_| Error::StorageLimit)?;
				// Include the lineage itself, its four maps and one full
				// B-tree node per retained source or entry.
				let metadata = count
					.checked_add(1)
					.and_then(|n| n.checked_mul(INDEX_BYTES))
					.ok_or(Error::StorageLimit)?;
				reserve(&mut limits, INDEX_BYTES)?;
				reserve(&mut limits, metadata)?;
				bytes = bytes.checked_add(metadata).ok_or(Error::StorageLimit)?;
				staged.added.lineages.insert(owner.snapshot(), metadata);
				// The same source files can survive several independent links.
				// Pin each allocation for as long as its address is indexed.
				for files in lineage.source_storage() {
					work(&mut limits)?;
					staged.visit()?;
					let key = Arc::as_ptr(files).addr();
					if self.files.contains_key(&key) || staged.added.files.contains_key(&key) {
						continue;
					}
					let cost = files.retained_bytes();
					reserve(&mut limits, INDEX_BYTES)?;
					reserve(&mut limits, cost)?;
					bytes = bytes.checked_add(cost).ok_or(Error::StorageLimit)?;
					staged.added.files.insert(key, files.clone());
				}
			}
			for history in histories {
				work(&mut limits)?;
				let key = Arc::as_ptr(history).addr();
				if self.histories.contains_key(&key) || staged.added.histories.contains_key(&key) {
					continue;
				}
				limits.nodes = limits
					.nodes
					.checked_sub(history.storage_work())
					.ok_or(Error::WorkLimit)?;
				let cost = history.retained_bytes().map_err(|_| Error::StorageLimit)?;
				reserve(&mut limits, INDEX_BYTES)?;
				reserve(&mut limits, cost)?;
				bytes = bytes.checked_add(cost).ok_or(Error::StorageLimit)?;
				staged.added.histories.insert(key, (history.clone(), cost));
			}
		}
		let pending = staged.finish(max_matrix_bytes)?;
		self.commit(pending);
		Ok((bytes, limits))
	}
}

impl StagedStorage<'_> {
	fn publication(
		&mut self,
		owner: &VerifiedRoutineProgram,
		remaining: &mut CompileLimits,
	) -> Result<usize> {
		work(remaining)?;
		self.visit()?;
		let id = owner.snapshot();
		if self.prior.publications.contains_key(&id) || self.added.publications.contains_key(&id) {
			return Ok(0);
		}
		reserve(remaining, INDEX_BYTES)?;
		let mut bytes = owner.retained_bytes();
		let mut metadata = bytes;
		let mut local = BTreeSet::new();
		for payload in owner.captures().quantum.values() {
			work(remaining)?;
			self.visit()?;
			let matrices = match payload {
				QuantumPayload::Matrix { matrix, .. } => std::slice::from_ref(matrix),
				QuantumPayload::Channel(channel) => channel.operators(),
			};
			// The publication already counts each padded allocation once.
			// Discount it only on the first overlap with the previous walk.
			for matrix in matrices {
				work(remaining)?;
				let key = matrix.storage();
				if local.contains(&key) {
					self.visit()?;
					continue;
				}
				// Reserve both the publication-local set and any growth of
				// the staged and committed live indices before insertion.
				reserve(remaining, INDEX_BYTES)?;
				let shared =
					self.prior.matrices.contains(&key) || self.added.matrices.contains(&key);
				if !shared {
					reserve(remaining, INDEX_BYTES)?;
				}
				// A publication lease owns its non-matrix share. The matrix
				// lease follows the allocation across independent publications.
				metadata = metadata
					.checked_sub(matrix.bytes())
					.ok_or(Error::StorageLimit)?;
				local.insert(key);
				if self.matrix(matrix)? == 0 {
					bytes = bytes
						.checked_sub(matrix.bytes())
						.ok_or(Error::Budget("shared matrix storage"))?;
				}
			}
		}
		reserve(remaining, bytes)?;
		self.added
			.publications
			.insert(id, (owner.clone(), metadata));
		Ok(bytes)
	}
}

fn reserve(remaining: &mut CompileLimits, bytes: usize) -> Result<()> {
	remaining.storage_bytes = remaining
		.storage_bytes
		.checked_sub(bytes)
		.ok_or(Error::StorageLimit)?;
	Ok(())
}

fn work(remaining: &mut CompileLimits) -> Result<()> {
	remaining.nodes = remaining.nodes.checked_sub(1).ok_or(Error::WorkLimit)?;
	Ok(())
}
