//! Preflight structured payload walks without expanding repeated oracle calls.
use super::{Program, Verified, artifact, source_storage};
use crate::{BudgetLease, BudgetLedger, Error, LanguageError};
use quest_language::quantum::RetainedStorage;

/// Cache bounds when a publication changes. Request admission must be
/// able to reserve its first traversal without walking the banks itself.
#[derive(Debug, Clone, Default)]
pub(super) struct StorageWalk {
	bytes: usize,
	work: usize,
	evidence_bytes: usize,
}

impl Program<Verified> {
	pub(crate) const fn storage_walk_bytes(&self) -> usize {
		self.state.walk.bytes
	}

	pub(crate) const fn storage_walk_work(&self) -> usize {
		self.state.walk.work.saturating_add(
			self.state
				.walk
				.evidence_bytes
				.div_ceil(artifact::EVIDENCE_BYTE_ALLOWANCE),
		)
	}

	pub(super) fn refresh_evidence(&mut self) -> Result<(), LanguageError> {
		// One work unit per encoded byte bounds nested evidence and
		// specialization visits, including the values of immutable arrays.
		self.state.walk.evidence_bytes = artifact::evidence_storage(&(
			&self.state.artifact_sources,
			&self.state.artifact_publishers,
			&self.state.compilation_evidence,
			&self.state.specializations,
		))
		.map_err(|_| LanguageError::Budget("artifact evidence storage"))?;
		Ok(())
	}

	pub(super) fn refresh_walk(&mut self) {
		let state = &mut self.state;
		let mut work = state
			.sources
			.iter()
			.count()
			.saturating_add(state.exact_captures.len())
			.saturating_add(state.locations.len())
			.saturating_add(1);
		let mut bytes = 0usize;
		for (visits, scratch) in state
			.origin
			.iter()
			.chain(&state.embedded_origins)
			.map(|region| (region.storage_walk_work(), region.storage_walk_bytes()))
			.chain(
				state
					.payloads
					.values()
					.map(|payload| (payload.storage_walk_work(), payload.storage_walk_bytes())),
			)
			.chain(
				state
					.oracles
					.values()
					.map(|oracle| (oracle.storage_walk_work(), oracle.storage_walk_bytes())),
			) {
			work = work.saturating_add(1).saturating_add(visits);
			bytes = bytes.saturating_add(scratch);
		}
		state.walk.work = work;
		state.walk.bytes = bytes;
	}

	pub(super) fn extra_storage(
		&self,
		storage: &mut RetainedStorage,
	) -> Result<usize, LanguageError> {
		let mut bytes = self
			.state
			.origin
			.as_ref()
			.map(|region| region.retained_bytes_with(storage))
			.transpose()?
			.unwrap_or(0);
		bytes = bytes
			.checked_add(self.state.walk.evidence_bytes)
			.ok_or(LanguageError::Budget("artifact evidence storage"))?;
		for region in &self.state.embedded_origins {
			bytes = bytes
				.checked_add(region.retained_bytes_with(storage)?)
				.ok_or(LanguageError::Budget("embedded provenance storage"))?;
		}
		for angle in self.state.exact_captures.values() {
			bytes = bytes
				.checked_add(angle.retained_bytes()?)
				.and_then(|n| n.checked_add(64))
				.ok_or(LanguageError::Budget("exact capture storage"))?;
		}
		for payload in self.state.payloads.values() {
			bytes = bytes
				.checked_add(
					payload
						.retained_bytes_with(storage)
						.ok_or(LanguageError::Budget("payload storage"))?,
				)
				.and_then(|n| n.checked_add(64))
				.ok_or(LanguageError::Budget("payload storage"))?;
		}
		for oracle in self.state.oracles.values() {
			bytes = bytes
				.checked_add(storage.oracle(oracle)?)
				.ok_or(LanguageError::Budget("oracle storage"))?;
		}
		Ok(bytes)
	}
	/// Retained syntax, SSA, captures, oracle bodies and source metadata.
	/// Shared matrix and oracle allocations count once per walk.
	/// # Errors
	/// Rejects accounting overflow.
	pub fn retained_bytes(&self) -> Result<usize, LanguageError> {
		self.retained_bytes_with(&mut RetainedStorage::default())
	}

	pub(crate) fn retained_bytes_with(
		&self,
		storage: &mut RetainedStorage,
	) -> Result<usize, LanguageError> {
		let mut bytes = self
			.state
			.retained_ir
			.checked_add(self.extra_storage(storage)?)
			.and_then(|n| n.checked_add(self.provenance().heap_bytes().ok()?))
			.and_then(|n| n.checked_add(source_storage(&self.state.sources).ok()?))
			.and_then(|n| n.checked_add(std::mem::size_of_val(self.state.captures.as_ref())))
			.and_then(|n| n.checked_add(std::mem::size_of_val(self.state.locations.as_ref())))
			.and_then(|n| n.checked_add(std::mem::size_of::<Self>()))
			.ok_or(LanguageError::Budget("structured retained storage"))?;
		// Bodies can be shared across bank keys, but every BTreeMap entry and
		// its node storage remains live. Triple the pair size to cover sparse
		// nodes/capacity and add pointer/header room per entry.
		let bank_pair = std::mem::size_of::<(usize, crate::OracleFragment)>();
		let bank_entry = bank_pair
			.checked_mul(3)
			.and_then(|n| n.checked_add(std::mem::size_of::<[usize; 8]>()))
			.ok_or(LanguageError::Budget("structured oracle bank"))?;
		let bank_bytes = self
			.state
			.oracles
			.len()
			.checked_mul(bank_entry)
			.and_then(|n| {
				n.checked_add(std::mem::size_of::<
					std::collections::BTreeMap<usize, crate::OracleFragment>,
				>())
			})
			.and_then(|n| n.checked_add(std::mem::size_of::<[usize; 2]>()))
			.ok_or(LanguageError::Budget("structured oracle bank"))?;
		bytes = bytes
			.checked_add(bank_bytes)
			.ok_or(LanguageError::Budget("structured retained storage"))?;
		for location in self.state.locations.iter() {
			bytes = bytes
				.checked_add(location.file.capacity())
				.ok_or(LanguageError::Budget("structured source locations"))?;
		}
		Ok(bytes)
	}
}

impl BudgetLedger {
	pub(crate) fn admit_structured(
		&self,
		program: &Program<Verified>,
		report_bytes: usize,
	) -> crate::Result<BudgetLease> {
		self.admit_program(
			program.storage_walk_bytes(),
			program.storage_walk_work(),
			report_bytes,
			|walk| {
				program
					.retained_bytes_with(walk)
					.map_err(|_| Error::StorageLimit)
			},
		)
	}

	pub(super) fn publish_structured(
		&self,
		program: &Program<Verified>,
		storage: BudgetLease,
		report_bytes: usize,
		max_bytes: usize,
	) -> crate::Result<BudgetLease> {
		self.publish_program(
			program.storage_walk_bytes(),
			program.storage_walk_work(),
			storage,
			|walk| {
				let bytes = program
					.retained_bytes_with(walk)
					.map_err(|_| Error::StorageLimit)?;
				if bytes > max_bytes {
					return Err(Error::StorageLimit);
				}
				bytes.checked_add(report_bytes).ok_or(Error::StorageLimit)
			},
		)
	}
}
