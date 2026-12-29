//! Allocation-identity accounting for immutable payload graphs.
mod definition;
mod routine;
pub use definition::DefinitionStorage;
mod semantic;
#[cfg(test)]
mod tests;

use super::{Error, Operation, OracleFragment, Result};
use crate::matrix::{KrausChannel, MatrixStorage, NumericalOperator};
use crate::{
	routine::FiniteHistory,
	ssa::{SnapshotId, VerifiedRoutineProgram},
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

// Include a staged and a committed B-tree node for each live identity.
pub(super) const INDEX_BYTES: usize = 1024;

/// A scoped walk over one or more live programs. The walk retains the counted
/// matrices and oracle bodies so their allocation addresses cannot be reused.
#[derive(Debug, Default)]
pub struct RetainedStorage {
	matrices: BTreeSet<MatrixStorage>,
	oracles: BTreeMap<usize, OracleFragment>,
	publications: BTreeMap<SnapshotId, (VerifiedRoutineProgram, usize)>,
	histories: BTreeMap<usize, (Arc<FiniteHistory>, usize)>,
	files: BTreeMap<usize, Arc<crate::routine::link::Files>>,
	lineages: BTreeMap<SnapshotId, usize>,
	matrix_bytes: usize,
	shared: BTreeSet<DefinitionStorage>,
	share_captures: bool,
}

impl RetainedStorage {
	/// An optimizer lease can retain each component of the immutable capture
	/// bank by allocation. Independent construction instead admits each
	/// verified snapshot with the complete non-matrix bank allowance.
	#[doc(hidden)]
	#[must_use]
	pub fn for_publication() -> Self {
		Self {
			share_captures: true,
			..Self::default()
		}
	}

	/// Distinct padded matrix payloads counted so far.
	#[must_use]
	pub const fn matrix_bytes(&self) -> usize {
		self.matrix_bytes
	}
	/// One owned allocation key per distinct matrix in this walk.
	pub fn matrices(&self) -> impl ExactSizeIterator<Item = &MatrixStorage> {
		self.matrices.iter()
	}

	/// Live identity indexes, including staged growth during a walk.
	#[doc(hidden)]
	#[must_use]
	pub const fn index_bytes(&self) -> usize {
		self.definition_count()
			.saturating_add(self.matrices.len())
			.saturating_add(self.oracles.len())
			.saturating_mul(INDEX_BYTES)
	}

	/// Admit the allocation and its identity index together with the
	/// caller's full matrix request. Only then grow the shared index.
	/// # Errors
	/// Propagates admission failures and storage arithmetic overflow.
	#[doc(hidden)]
	pub fn retain_matrix<T, E: From<Error>>(
		&mut self,
		matrix: &NumericalOperator,
		admit: impl FnOnce(usize, usize) -> std::result::Result<T, E>,
	) -> std::result::Result<T, E> {
		if self.matrices.contains(&matrix.storage()) {
			return admit(0, 0);
		}
		let admitted = admit(matrix.bytes(), INDEX_BYTES)?;
		self.matrix(matrix)?;
		Ok(admitted)
	}

	/// Count a numerical payload and return the increase in live bytes.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn matrix(&mut self, matrix: &NumericalOperator) -> Result<usize> {
		self.measure(|walk| walk.matrix(matrix))
	}
	/// Count a shared oracle body including all of its nested payloads.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn oracle(&mut self, oracle: &OracleFragment) -> Result<usize> {
		self.measure(|walk| walk.oracle(oracle))
	}
	pub(crate) fn payload(&mut self, payload: &crate::QuantumPayload) -> Result<usize> {
		self.measure(|walk| {
			let (metadata, matrices) = match payload {
				crate::QuantumPayload::Matrix {
					matrix,
					control_states,
				} => (control_states.len(), walk.matrix(matrix)?),
				crate::QuantumPayload::Channel(channel) => {
					(size_of_val(channel.operators()), walk.channel(channel)?)
				}
			};
			metadata
				.checked_add(const { 3 * size_of::<usize>() })
				.and_then(|n| n.checked_add(matrices))
				.ok_or(Error::Budget("payload storage"))
		})
	}
	pub(super) fn stage(&self) -> StagedStorage<'_> {
		StagedStorage {
			prior: self,
			added: Self {
				share_captures: self.share_captures,
				..Self::default()
			},
			visits: 0,
			local_matrix_bytes: 0,
			angle_stack_bytes: 0,
		}
	}
	pub(super) fn commit(&mut self, pending: PendingStorage) {
		if self.matrices.is_empty()
			&& self.oracles.is_empty()
			&& self.publications.is_empty()
			&& self.shared.is_empty()
		{
			*self = pending.added;
			return;
		}
		self.matrix_bytes = pending.total;
		self.matrices.extend(pending.added.matrices);
		self.oracles.extend(pending.added.oracles);
		self.publications.extend(pending.added.publications);
		self.histories.extend(pending.added.histories);
		self.files.extend(pending.added.files);
		self.shared.extend(pending.added.shared);
		self.lineages.extend(pending.added.lineages);
	}
	pub(crate) fn measure(
		&mut self,
		count: impl FnOnce(&mut StagedStorage<'_>) -> Result<usize>,
	) -> Result<usize> {
		self.measure_with_limit(usize::MAX, count)
	}

	pub(crate) fn measure_with_limit(
		&mut self,
		max_matrix_bytes: usize,
		count: impl FnOnce(&mut StagedStorage<'_>) -> Result<usize>,
	) -> Result<usize> {
		let mut staged = self.stage();
		let bytes = count(&mut staged)?;
		let pending = staged.finish(max_matrix_bytes)?;
		self.commit(pending);
		Ok(bytes)
	}
}

/// Collect only new allocations. A failed push drops its entire proposal.
pub struct StagedStorage<'a> {
	prior: &'a RetainedStorage,
	visits: usize,
	// The compile allowance includes each publication's local matrix set.
	// Source traversal reuses a single stack allowance across all actuals.
	local_matrix_bytes: usize,
	angle_stack_bytes: usize,
	added: RetainedStorage,
}
pub(super) struct PendingStorage {
	added: RetainedStorage,
	total: usize,
	pub(super) remaining: usize,
}
/// Checked at publication so a caller can admit the walk before allocating.
#[derive(Clone, Copy, Debug)]
pub(super) struct StorageUsage {
	pub(super) matrix_bytes: usize,
	pub(super) walk_bytes: usize,
	pub(super) walk_work: usize,
}
impl StagedStorage<'_> {
	fn visit(&mut self) -> Result<()> {
		self.record_visits(1)
	}
	fn record_visits(&mut self, count: usize) -> Result<()> {
		self.visits = self
			.visits
			.checked_add(count)
			.ok_or(Error::Budget("payload walk work"))?;
		Ok(())
	}
	/// Complete the fresh walk of a single immutable region.
	pub(super) fn admit(self, limit: usize) -> Result<StorageUsage> {
		// Allow one full B-tree node per entry in both a staged and a
		// committed index. Each node holds at most eleven inline entries,
		// twelve child pointers and a header on this toolchain.
		let walk_bytes = self
			.added
			.matrices
			.len()
			.checked_add(self.added.oracles.len())
			.and_then(|n| n.checked_add(self.added.publications.len()))
			.and_then(|n| n.checked_add(self.added.histories.len()))
			.and_then(|n| n.checked_add(self.added.lineages.len()))
			.and_then(|n| n.checked_add(self.added.files.len()))
			.and_then(|n| n.checked_add(self.added.shared.len()))
			.and_then(|entries| entries.checked_mul(INDEX_BYTES))
			.and_then(|n| n.checked_add(self.local_matrix_bytes))
			.and_then(|n| n.checked_add(self.angle_stack_bytes))
			.ok_or(Error::Budget("payload walk storage"))?;
		let walk_work = self.visits;
		let matrix_bytes = self.finish(limit)?.total;
		Ok(StorageUsage {
			matrix_bytes,
			walk_bytes,
			walk_work,
		})
	}
	pub(super) fn matrix(&mut self, matrix: &NumericalOperator) -> Result<usize> {
		self.visit()?;
		self.insert_matrix(matrix)
	}
	fn insert_matrix(&mut self, matrix: &NumericalOperator) -> Result<usize> {
		let key = matrix.storage();
		if self.prior.matrices.contains(&key) || !self.added.matrices.insert(key) {
			return Ok(0);
		}
		self.added.matrix_bytes = self
			.added
			.matrix_bytes
			.checked_add(matrix.bytes())
			.ok_or(Error::Budget("matrix bytes"))?;
		Ok(matrix.bytes())
	}
	pub(super) fn oracle(&mut self, fragment: &OracleFragment) -> Result<usize> {
		self.visit()?;
		let key = fragment.storage_identity();
		if self.prior.oracles.contains_key(&key) || self.added.oracles.contains_key(&key) {
			return Ok(0);
		}
		self.added.oracles.insert(key, fragment.clone());
		let initial = fragment.body_storage_bytes()?;
		fragment
			.operations()
			.iter()
			.try_fold(initial, |sum, operation| {
				let payload = self.operation(operation)?;
				sum.checked_add(operation.operand_storage_bytes()?)
					.and_then(|n| n.checked_add(payload))
					.ok_or(Error::Budget("oracle storage"))
			})
	}
	fn channel(&mut self, channel: &KrausChannel) -> Result<usize> {
		channel.operators().iter().try_fold(0usize, |sum, matrix| {
			sum.checked_add(self.matrix(matrix)?)
				.ok_or(Error::Budget("channel storage"))
		})
	}
	pub(super) fn operation(&mut self, operation: &Operation) -> Result<usize> {
		self.visit()?;
		match operation {
			Operation::Numerical { matrix, .. } => self.matrix(matrix),
			Operation::Oracle { fragment, .. } => self.oracle(fragment),
			Operation::Channel { channel, .. } => self.channel(channel),
			// operand_storage_bytes already includes the boxed body's operands.
			Operation::Conditional { operation, .. } => self.operation(operation),
			_ => Ok(0),
		}
	}
	pub(super) fn finish(self, limit: usize) -> Result<PendingStorage> {
		let total = self
			.prior
			.matrix_bytes
			.checked_add(self.added.matrix_bytes)
			.ok_or(Error::Budget("program matrix bytes"))?;
		let remaining = limit
			.checked_sub(total)
			.ok_or(Error::Budget("program matrix bytes"))?;
		Ok(PendingStorage {
			added: self.added,
			total,
			remaining,
		})
	}
}

impl crate::QuantumPayload {
	/// Bound visits including all Kraus handles, even when matrices alias.
	#[must_use]
	pub fn storage_walk_work(&self) -> usize {
		match self {
			Self::Matrix { .. } => 1,
			Self::Channel(channel) => channel.operators().len(),
		}
	}
	/// Scratch for a retained walk assuming all the matrices are distinct.
	#[must_use]
	pub fn storage_walk_bytes(&self) -> usize {
		self.storage_walk_work().saturating_mul(INDEX_BYTES)
	}
}
