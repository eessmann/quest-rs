//! Include the entire verified capture bank, even unused payloads.
use super::{Arc, Error, FiniteHistory, INDEX_BYTES, Result, RetainedStorage, StagedStorage};
use crate::{QuantumPayload, semantic::CompileLimits, ssa::VerifiedRoutineProgram};
use std::collections::BTreeSet;

impl RetainedStorage {
	pub(super) fn publication(
		&mut self,
		owner: &VerifiedRoutineProgram,
		max_matrix_bytes: usize,
		mut limits: CompileLimits,
	) -> Result<(usize, CompileLimits)> {
		let bytes = self.measure_with_limit(max_matrix_bytes, |walk| {
			walk.publication(owner, &mut limits)
		})?;
		Ok((bytes, limits))
	}
}

// Charge every use of a shared source and both checked coefficient tables.
// Only the source walk uses a doubling stack of references.
fn angle_walk(angle: &crate::Angle) -> Result<(usize, usize)> {
	let crate::angle::AngleExpr::Symbolic(expression) = angle.expression() else {
		let visits =
			usize::try_from(angle.equivalence_work_estimate()?).map_err(|_| Error::WorkLimit)?;
		return Ok((visits, 0));
	};
	let visits = expression.storage_visits().ok_or(Error::WorkLimit)?;
	let stack = expression
		.source_node_count()
		.max(2)
		.checked_mul(size_of::<[usize; 2]>())
		.ok_or(Error::StorageLimit)?;
	Ok((visits, stack))
}

impl StagedStorage<'_> {
	// Use the same charges for admission now and for the later compiler walk.
	fn charge(&mut self, limits: &mut CompileLimits, count: usize) -> Result<()> {
		limits.nodes = limits.nodes.checked_sub(count).ok_or(Error::WorkLimit)?;
		self.record_visits(count)
	}

	fn angle_key(
		&mut self,
		angle: &crate::Angle,
		limits: &mut CompileLimits,
	) -> Result<Option<super::DefinitionStorage>> {
		let (visits, scratch) = angle_walk(angle)?;
		self.charge(limits, visits)?;
		if scratch > limits.storage_bytes {
			return Err(Error::StorageLimit);
		}
		self.angle_stack_bytes = self.angle_stack_bytes.max(scratch);
		super::DefinitionStorage::angle(angle)
	}

	pub(crate) fn actuals(
		&mut self,
		call: &crate::routine::BoundInvocation,
		limits: &mut CompileLimits,
	) -> Result<usize> {
		let mut bytes = 0usize;
		// Visit every target, including dyadic radians, before inspecting
		// any of its (at most four) coefficient lengths.
		self.charge(limits, call.arguments().len())?;
		for key in call.actuals()? {
			bytes = bytes
				.checked_add(self.shared(key, limits)?)
				.ok_or(Error::StorageLimit)?;
		}
		for angle in call.symbolic().angles() {
			if let Some(key) = self.angle_key(angle, limits)? {
				bytes = bytes
					.checked_add(self.shared(key, limits)?)
					.ok_or(Error::StorageLimit)?;
			}
		}
		Ok(bytes)
	}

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

	pub(crate) fn definition<'a>(
		&mut self,
		owner: &VerifiedRoutineProgram,
		limits: &mut CompileLimits,
		lineage: Option<&crate::routine::link::Lineage>,
		histories: impl Iterator<Item = &'a Arc<FiniteHistory>>,
	) -> Result<usize> {
		let mut bytes = self.publication(owner, limits)?;
		if !self.prior.lineages.contains_key(&owner.snapshot())
			&& !self.added.lineages.contains_key(&owner.snapshot())
		{
			if let Some(lineage) = lineage {
				let count = lineage.index_entries().map_err(|_| Error::StorageLimit)?;
				let declarations = lineage
					.declaration_bytes()
					.map_err(|_| Error::StorageLimit)?;
				// The shared lineage owns the ordered declarations. Charge
				// them as a flat array alongside the header and map nodes.
				let metadata = count
					.checked_add(1)
					.and_then(|n| n.checked_mul(INDEX_BYTES))
					.and_then(|n| n.checked_add(declarations))
					.ok_or(Error::StorageLimit)?;
				reserve(limits, INDEX_BYTES)?;
				reserve(limits, metadata)?;
				bytes = bytes.checked_add(metadata).ok_or(Error::StorageLimit)?;
				self.added.lineages.insert(owner.snapshot(), metadata);
				// The same source files can survive several independent links.
				// Pin each allocation for as long as its address is indexed.
				for files in lineage.source_storage() {
					self.charge(limits, 1)?;
					bytes = bytes
						.checked_add(self.file(files, limits)?)
						.ok_or(Error::StorageLimit)?;
				}
			}
			for history in histories {
				self.charge(limits, 1)?;
				let key = Arc::as_ptr(history).addr();
				if self.prior.histories.contains_key(&key)
					|| self.added.histories.contains_key(&key)
				{
					continue;
				}
				self.charge(limits, history.storage_work())?;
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
		self.charge(limits, 1)?;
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
		self.charge(remaining, 1)?;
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
			self.charge(remaining, 1)?;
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
				self.charge(remaining, 1)?;
				let key = matrix.storage();
				if local.contains(&key) {
					continue;
				}
				// Reserve both the publication-local set and any growth of
				// the staged and committed live indices before insertion.
				reserve(remaining, INDEX_BYTES)?;
				self.local_matrix_bytes = self
					.local_matrix_bytes
					.checked_add(INDEX_BYTES)
					.ok_or(Error::StorageLimit)?;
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
				if self.insert_matrix(matrix)? == 0 {
					bytes = bytes
						.checked_sub(matrix.bytes())
						.ok_or(Error::Budget("shared matrix storage"))?;
				}
			}
		}
		if self.prior.share_captures {
			for angle in owner.captures().exact.values() {
				let Some(key) = self.angle_key(angle, remaining)? else {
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
		staged.charge(&mut limits, 1)?;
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
		// Reuse the same scratch between source walks.
		let mut stack = 0usize;
		for angle in owner.captures().exact.values() {
			let (visits, scratch) = angle_walk(angle).unwrap_or((usize::MAX, usize::MAX));
			stack = stack.max(scratch);
			entries = entries.saturating_add(1);
			work = work.saturating_add(2).saturating_add(visits);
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
		self.publication(owner, usize::MAX, limits)
			.map(|(bytes, _)| bytes)
	}
}
