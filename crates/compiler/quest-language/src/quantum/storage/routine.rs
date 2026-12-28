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
		call: Option<&crate::routine::BoundInvocation>,
	) -> Result<(usize, CompileLimits)> {
		let mut staged = self.stage();
		let mut bytes = staged.definition(owner, &mut limits, lineage, histories)?;
		if let Some(call) = call {
			for key in call.actuals()? {
				bytes = bytes
					.checked_add(staged.shared(key, &mut limits)?)
					.ok_or(Error::StorageLimit)?;
			}
			for angle in call.symbolic().angles() {
				if let Some(key) = angle_key(angle, limits)? {
					bytes = bytes
						.checked_add(staged.shared(key, &mut limits)?)
						.ok_or(Error::StorageLimit)?;
				}
			}
		}
		let pending = staged.finish(max_matrix_bytes)?;
		self.commit(pending);
		Ok((bytes, limits))
	}
}

impl StagedStorage<'_> {
	fn file(
		&mut self,
		files: &Arc<crate::routine::link::Files>,
		limits: &mut CompileLimits,
	) -> Result<usize> {
		let key = Arc::as_ptr(files).addr();
		if self.prior.files.contains_key(&key) || self.added.files.contains_key(&key) {
			return Ok(0);
		}
		let cost = files.retained_bytes();
		reserve(limits, INDEX_BYTES)?;
		reserve(limits, cost)?;

		self.added.files.insert(key, files.clone());
		Ok(cost)
	}

	fn definition<'a>(
		&mut self,
		owner: &VerifiedRoutineProgram,
		limits: &mut CompileLimits,
		lineage: Option<&crate::routine::link::Lineage>,
		histories: impl Iterator<Item = &'a Arc<FiniteHistory>>,
	) -> Result<usize> {
		let mut bytes = self.publication(owner, limits)?;
		if !self.prior.lineages.contains_key(&owner.snapshot()) {
			if let Some(lineage) = lineage {
				let count = lineage.index_entries().map_err(|_| Error::StorageLimit)?;
				// Include the lineage itself, its four maps and one full
				// B-tree node per retained source or entry.
				let metadata = count
					.checked_add(1)
					.and_then(|n| n.checked_mul(INDEX_BYTES))
					.ok_or(Error::StorageLimit)?;
				reserve(limits, INDEX_BYTES)?;
				reserve(limits, metadata)?;
				bytes = bytes.checked_add(metadata).ok_or(Error::StorageLimit)?;
				self.added.lineages.insert(owner.snapshot(), metadata);
				// The same source files can survive several independent links.
				// Pin each allocation for as long as its address is indexed.
				for files in lineage.source_storage() {
					work(limits)?;
					self.visit()?;
					bytes = bytes
						.checked_add(self.file(files, limits)?)
						.ok_or(Error::StorageLimit)?;
				}
			}
			for history in histories {
				work(limits)?;
				let key = Arc::as_ptr(history).addr();
				if self.prior.histories.contains_key(&key)
					|| self.added.histories.contains_key(&key)
				{
					continue;
				}
				limits.nodes = limits
					.nodes
					.checked_sub(history.storage_work())
					.ok_or(Error::WorkLimit)?;
				let cost = history.retained_bytes().map_err(|_| Error::StorageLimit)?;
				reserve(limits, INDEX_BYTES)?;
				reserve(limits, cost)?;
				bytes = bytes.checked_add(cost).ok_or(Error::StorageLimit)?;
				self.added.histories.insert(key, (history.clone(), cost));
			}
		}

		Ok(bytes)
	}

	fn shared(
		&mut self,
		key: super::DefinitionStorage,
		limits: &mut CompileLimits,
	) -> Result<usize> {
		work(limits)?;
		if self.prior.shared.contains(&key) || self.added.shared.contains(&key) {
			return Ok(0);
		}
		reserve(limits, INDEX_BYTES)?;
		let cost = key.bytes();
		reserve(limits, cost)?;
		self.added.shared.insert(key);
		Ok(cost)
	}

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
		let mut shared = 0usize;
		let mut local = BTreeSet::new();
		for payload in owner.captures().quantum.values() {
			work(remaining)?;
			self.visit()?;
			if self.prior.share_captures {
				let key = super::DefinitionStorage::payload(payload)?;
				metadata = metadata
					.checked_sub(key.bytes())
					.ok_or(Error::StorageLimit)?;
				bytes = bytes.checked_sub(key.bytes()).ok_or(Error::StorageLimit)?;
				shared = shared
					.checked_add(self.shared(key, remaining)?)
					.ok_or(Error::StorageLimit)?;
			}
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
		if self.prior.share_captures {
			for angle in owner.captures().exact.values() {
				let Some(key) = angle_key(angle, *remaining)? else {
					continue;
				};
				metadata = metadata
					.checked_sub(key.bytes())
					.ok_or(Error::StorageLimit)?;
				bytes = bytes.checked_sub(key.bytes()).ok_or(Error::StorageLimit)?;
				shared = shared
					.checked_add(self.shared(key, remaining)?)
					.ok_or(Error::StorageLimit)?;
			}
			let table = owner
				.retained_bytes()
				.checked_sub(owner.capture_bytes())
				.ok_or(Error::StorageLimit)?;
			let bank = metadata.checked_sub(table).ok_or(Error::StorageLimit)?;
			metadata = table;
			bytes = bytes.checked_sub(bank).ok_or(Error::StorageLimit)?;
			for key in super::DefinitionStorage::captures(owner.captures(), bank)? {
				shared = shared
					.checked_add(self.shared(key, remaining)?)
					.ok_or(Error::StorageLimit)?;
			}
		}
		reserve(remaining, bytes)?;
		bytes = bytes.checked_add(shared).ok_or(Error::StorageLimit)?;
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

fn angle_key(
	angle: &crate::Angle,
	limits: CompileLimits,
) -> Result<Option<super::DefinitionStorage>> {
	// retained_bytes traverses exact sources with a doubling stack.
	// This scratch is reusable as soon as the key has been measured.
	if angle.is_exact() {
		let nodes =
			usize::try_from(angle.equivalence_work_estimate()?).map_err(|_| Error::StorageLimit)?;
		let scratch = nodes
			.max(2)
			.checked_mul(size_of::<[usize; 2]>())
			.ok_or(Error::StorageLimit)?;
		if scratch > limits.storage_bytes {
			return Err(Error::StorageLimit);
		}
	}
	super::DefinitionStorage::angle(angle)
}

fn work(remaining: &mut CompileLimits) -> Result<()> {
	remaining.nodes = remaining.nodes.checked_sub(1).ok_or(Error::WorkLimit)?;
	Ok(())
}

#[cfg(feature = "templates")]
impl RetainedStorage {
	pub(crate) fn source(
		&mut self,
		owner: &VerifiedRoutineProgram,
		lineage: Option<&crate::routine::link::Lineage>,
		files: &Arc<crate::routine::link::Files>,
		source: usize,
		syntax: (crate::semantic::template::SyntaxStorage, usize),
		mut limits: CompileLimits,
	) -> Result<usize> {
		use super::DefinitionStorage;
		let mut staged = self.stage();
		let mut bytes = staged.definition(
			owner,
			&mut limits,
			lineage,
			lineage
				.into_iter()
				.flat_map(crate::routine::link::Lineage::histories),
		)?;
		// Even source-free builders own empty files outside their lineage.
		work(&mut limits)?;
		for amount in [
			staged.file(files, &mut limits)?,
			staged.shared(
				DefinitionStorage::source(owner.snapshot(), source),
				&mut limits,
			)?,
			staged.shared(DefinitionStorage::syntax(syntax.0, syntax.1), &mut limits)?,
		] {
			bytes = bytes.checked_add(amount).ok_or(Error::StorageLimit)?;
		}
		let pending = staged.finish(usize::MAX)?;
		self.commit(pending);
		Ok(bytes)
	}

	pub(crate) fn source_walk(
		owner: &VerifiedRoutineProgram,
		lineage: Option<&crate::routine::link::Lineage>,
	) -> (usize, usize) {
		// Add source, syntax and caller files to the verified owner.
		let (visits, scratch) = Self::execution_walk(owner);
		let mut work = visits.saturating_add(3);
		let mut entries = 3usize;
		if let Some(lineage) = lineage {
			let files = lineage.source_storage().count();
			work = work.saturating_add(files);
			entries = entries.saturating_add(1).saturating_add(files);
			for history in lineage.histories() {
				entries = entries.saturating_add(1);
				work = work
					.saturating_add(1)
					.saturating_add(history.storage_work());
			}
		}
		(
			work,
			scratch.saturating_add(entries.saturating_mul(INDEX_BYTES)),
		)
	}
}

impl RetainedStorage {
	/// Reserve the verified owner and the immutable parts of its bank.
	#[doc(hidden)]
	#[must_use]
	pub fn execution_walk(owner: &VerifiedRoutineProgram) -> (usize, usize) {
		let (mut work, mut entries) = (4usize, 4usize);
		for payload in owner.captures().quantum.values() {
			let matrices = payload.storage_walk_work();
			// Each matrix may require both a local and a staged index.
			work = work.saturating_add(2).saturating_add(matrices);
			entries = entries
				.saturating_add(1)
				.saturating_add(matrices.saturating_mul(2));
		}
		// The symbolic source walk uses a doubling stack of references.
		// Reuse that scratch for the next angle.
		let mut stack = 0usize;
		for angle in owner.captures().exact.values() {
			let nodes = angle
				.equivalence_work_estimate()
				.ok()
				.and_then(|n| usize::try_from(n).ok())
				.unwrap_or(usize::MAX);
			if angle.is_exact() {
				stack = stack.max(nodes.max(2).saturating_mul(size_of::<[usize; 2]>()));
			}
			entries = entries.saturating_add(1);
			work = work.saturating_add(2).saturating_add(nodes);
		}
		(
			work,
			entries.saturating_mul(INDEX_BYTES).saturating_add(stack),
		)
	}

	/// Account for an independently verified execution on the same walk as its source.
	/// # Errors
	/// Rejects overflow while measuring or indexing the execution.
	#[doc(hidden)]
	pub fn execution(&mut self, owner: &VerifiedRoutineProgram) -> Result<usize> {
		let limits = CompileLimits {
			nodes: usize::MAX,
			storage_bytes: usize::MAX,
			..Default::default()
		};
		self.publication(owner, usize::MAX, limits, None, std::iter::empty(), None)
			.map(|(bytes, _)| bytes)
	}
}
