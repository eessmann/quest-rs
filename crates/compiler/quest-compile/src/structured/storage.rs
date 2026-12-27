//! Preflight structured payload walks without expanding repeated oracle calls.
use super::{CompilationEvidence, FiniteSourceEvidence, InputSpecialization, ssa};
use super::{Program, Verified, artifact, source_storage};
use crate::{BudgetLease, BudgetLedger, Error, LanguageError};
use quest_language::quantum::RetainedStorage;
use std::sync::Arc;

/// Cache bounds when a publication changes. Request admission must be
/// able to reserve its first traversal without walking the banks itself.
#[derive(Debug, Clone, Default)]
pub(super) struct StorageWalk {
	bytes: usize,
	work: usize,
	evidence_bytes: usize,
}

impl StorageWalk {
	const fn total_work(&self) -> usize {
		self.work.saturating_add(
			self.evidence_bytes
				.div_ceil(artifact::EVIDENCE_BYTE_ALLOWANCE),
		)
	}

	fn record(
		&mut self,
		sources: &[FiniteSourceEvidence],
		publishers: &[ssa::SnapshotId],
		evidence: &[CompilationEvidence],
		inputs: &[InputSpecialization],
	) -> Result<(), LanguageError> {
		// One work unit per encoded byte bounds nested records and immutable arrays.
		self.evidence_bytes = artifact::evidence_storage(&(sources, publishers, evidence, inputs))
			.map_err(|_| LanguageError::Budget("artifact evidence storage"))?;
		Ok(())
	}
}

impl Program<Verified> {
	pub(crate) const fn storage_walk_bytes(&self) -> usize {
		self.state.walk.bytes
	}

	pub(crate) const fn storage_walk_work(&self) -> usize {
		self.state.walk.total_work()
	}

	pub(super) fn refresh_evidence(&mut self) -> Result<(), LanguageError> {
		let state = &mut self.state;
		state.walk.record(
			&state.artifact_sources,
			&state.artifact_publishers,
			&state.compilation_evidence,
			&state.specializations,
		)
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

/// The facts and records of a checked invocation borrowed for one ledger
/// operation. Only the live publication and its lease own these allocations.
#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
pub(crate) struct Publication<'a> {
	input: &'a super::source::Invocation,
	entry: ssa::BlockId,
	loaded: bool,
	whole: Option<&'a crate::builder::WholeOrigin>,
	embedded: &'a [Arc<crate::BoundRegion>],
	provenance: &'a crate::PortableProvenance,
	walk: StorageWalk,
}

impl super::source::Invocation {
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn publication<'a>(
		&'a self,
		provenance: &'a crate::PortableProvenance,
	) -> crate::Result<Publication<'a>> {
		if provenance.claim().output()
			!= crate::OptimizerSnapshot::Structured(self.verified().snapshot())
		{
			return Err(Error::InvalidId);
		}
		let graph = self.verified().program();
		let ssa::RoutineBody::ControlFlow { entry } =
			graph.routine(graph.entry).ok_or(Error::InvalidId)?.body
		else {
			return Err(Error::InvalidId);
		};
		let (mut work, mut bytes) = self.original().storage_walk();
		if self.original().verified().snapshot() != self.verified().snapshot() {
			// Independent verification may have retained a different bank.
			// Allow a complete walk of both publications even for shared captures.
			let (visits, scratch) = RetainedStorage::execution_walk(self.verified());
			work = work.saturating_add(visits);
			bytes = bytes.saturating_add(scratch);
		}
		Ok(Publication {
			input: self,
			entry,
			loaded: false,
			whole: None,
			embedded: &[],
			provenance,
			walk: StorageWalk {
				bytes,
				work,
				..Default::default()
			},
		})
	}
}

#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
impl<'a> Publication<'a> {
	#[cfg(any(feature = "workers", feature = "synthesis"))]
	pub(super) const fn input(&self) -> &super::source::Invocation {
		self.input
	}
	#[cfg(any(feature = "workers", feature = "synthesis"))]
	pub(super) const fn provenance(&self) -> &crate::PortableProvenance {
		self.provenance
	}

	// The source and all older historical records stay live. Charge
	// only the appended evidence here. The enclosing state can move its
	// previous records into the published result without cloning them.
	#[cfg(any(feature = "workers", feature = "synthesis"))]
	pub(super) fn edited<'b>(
		&'b self,
		output: &'b super::source::Invocation,
		path: &'b crate::PortableProvenance,
		evidence: &'b [CompilationEvidence],
	) -> crate::Result<Publication<'b>> {
		if !std::ptr::eq(output.original(), self.input.original()) {
			return Err(Error::InvalidId);
		}
		let mut candidate = output.publication(path)?;
		candidate.loaded = self.loaded;
		candidate.whole = self.whole;
		candidate.embedded = self.embedded;
		if self.walk.evidence_bytes == 0 && !evidence.is_empty() {
			return candidate.records(&[], &[], evidence, &[]);
		}
		let added = if evidence.is_empty() {
			0
		} else {
			artifact::evidence_storage(&evidence).map_err(|_| Error::StorageLimit)?
		};
		candidate.walk.evidence_bytes = self
			.walk
			.evidence_bytes
			.checked_add(added)
			.ok_or(Error::StorageLimit)?;
		Ok(candidate)
	}
	pub(crate) fn cfg(&self) -> (&ssa::RoutineProgram, ssa::BlockId) {
		(self.input.verified().program(), self.entry)
	}

	pub(crate) fn records(
		mut self,
		sources: &'a [FiniteSourceEvidence],
		publishers: &'a [ssa::SnapshotId],
		evidence: &'a [CompilationEvidence],
		inputs: &'a [InputSpecialization],
	) -> crate::Result<Self> {
		self.loaded = !sources.is_empty();
		self.walk
			.record(sources, publishers, evidence, inputs)
			.map_err(|_| Error::StorageLimit)?;
		Ok(self)
	}

	pub(crate) fn whole(mut self, origin: &'a crate::builder::WholeOrigin) -> crate::Result<Self> {
		if origin.snapshot() != self.input.original().verified().snapshot() {
			return Err(Error::InvalidId);
		}
		self.whole = Some(origin);
		Ok(self)
	}

	pub(crate) const fn embedded(mut self, origins: &'a [Arc<crate::BoundRegion>]) -> Self {
		self.embedded = origins;
		self
	}

	pub(crate) fn current(&self) -> Option<&crate::BoundRegion> {
		self.whole
			.filter(|origin| {
				!self.loaded
					&& self.embedded.is_empty()
					&& origin.snapshot() == self.input.verified().snapshot()
			})
			.map(|origin| origin.input().as_ref())
	}

	fn regions(&self) -> impl Iterator<Item = &Arc<crate::BoundRegion>> {
		self.whole
			.into_iter()
			.map(crate::builder::WholeOrigin::input)
			.chain(self.embedded)
	}

	pub(crate) fn origins(&self) -> Option<impl Iterator<Item = &crate::BoundRegion>> {
		(!self.loaded).then(|| self.regions().map(AsRef::as_ref))
	}

	fn bounds(&self) -> (usize, usize) {
		self.regions().fold(
			(self.walk.total_work(), self.walk.bytes),
			|(work, bytes), origin| {
				let (visits, scratch) = RetainedStorage::origin_walk(origin);
				(work.saturating_add(visits), bytes.saturating_add(scratch))
			},
		)
	}

	fn measure(&self, storage: &mut RetainedStorage) -> crate::Result<usize> {
		let source = self
			.input
			.original()
			.retained_bytes_with(
				storage,
				super::CompileLimits {
					storage_bytes: usize::MAX,
					nodes: usize::MAX,
					..Default::default()
				},
			)
			.map_err(|_| Error::StorageLimit)?;
		let execution =
			if self.input.original().verified().snapshot() == self.input.verified().snapshot() {
				0
			} else {
				storage.execution(self.input.verified())?
			};
		let origins = self
			.regions()
			.try_fold(size_of_val(self.embedded), |total, origin| {
				total
					.checked_add(storage.origin(origin)?)
					.ok_or(Error::StorageLimit)
			})?;
		let path = self.provenance.heap_bytes()?;
		source
			.checked_add(execution)
			.and_then(|n| n.checked_add(origins))
			.and_then(|n| n.checked_add(self.walk.evidence_bytes))
			.and_then(|n| n.checked_add(path))
			.and_then(|n| n.checked_add(size_of::<StorageWalk>()))
			.and_then(|n| n.checked_add(size_of::<Option<crate::builder::WholeOrigin>>()))
			// Four evidence lists plus the embedded region handles.
			.and_then(|n| n.checked_add(size_of::<[Vec<()>; 5]>()))
			.and_then(|n| n.checked_add(size_of::<super::source::Invocation>()))
			.and_then(|n| n.checked_add(size_of::<crate::PortableProvenance>()))
			.ok_or(Error::StorageLimit)
	}

	pub(crate) fn admit(&self, ledger: &BudgetLedger, report: usize) -> crate::Result<BudgetLease> {
		let (work, bytes) = self.bounds();
		ledger.admit_program(bytes, work, report, |storage| self.measure(storage))
	}
	pub(crate) fn publish(
		&self,
		ledger: &BudgetLedger,
		trial: BudgetLease,
		report: usize,
		limit: usize,
	) -> crate::Result<BudgetLease> {
		let (work, bytes) = self.bounds();
		ledger.publish_program(bytes, work, trial, |storage| {
			let retained = self.measure(storage)?;
			if retained > limit {
				return Err(Error::StorageLimit);
			}
			retained.checked_add(report).ok_or(Error::StorageLimit)
		})
	}

	/// Keep the live source and incumbent while the pass constructs and
	/// independently verifies its trial. The lease transfers to publish.
	pub(crate) fn reserve_edit(
		&self,
		ledger: &BudgetLedger,
		bytes: usize,
	) -> crate::Result<BudgetLease> {
		let owner = self.input.verified();
		let graph = owner.program();
		// Bound every inspection before walking the tables. The retained
		// graph includes operands, modifiers, binding expressions and phases.
		let table = crate::classical::table_bytes(owner).map_err(|_| Error::StorageLimit)?;
		let visits = table
			.div_ceil(size_of::<usize>())
			.saturating_add(self.walk.total_work())
			.saturating_add(owner.captures().exact.len());
		ledger.charge_work(u64::try_from(visits).map_err(|_| Error::WorkLimit)?)?;
		let mut blocks = graph.blocks.len();
		let mut nodes = graph.blocks.iter().try_fold(0usize, |count, block| {
			count
				.checked_add(block.instructions.len())
				.ok_or(Error::WorkLimit)
		})?;
		for angle in owner.captures().exact.values() {
			ledger.charge_work(angle.equivalence_work_estimate()?)?;
		}
		for row in &graph.routines {
			let ssa::RoutineBody::Coherent(body) = &row.body else {
				continue;
			};
			blocks = blocks.checked_add(1).ok_or(Error::WorkLimit)?;
			nodes = nodes
				.checked_add(body.instructions.len())
				.and_then(|n| n.checked_add(body.phase.len()))
				.ok_or(Error::WorkLimit)?;
			for item in &body.instructions {
				if let ssa::CoherentOperation::Matrix { capture, .. } = item.operation {
					let Some(crate::QuantumPayload::Matrix { matrix, .. }) =
						owner.captures().quantum.get(&capture)
					else {
						return Err(Error::InvalidId);
					};
					let work = u64::try_from(matrix.dimension())
						.ok()
						.and_then(|n| n.checked_pow(3))
						.and_then(|n| n.checked_mul(16))
						.ok_or(Error::WorkLimit)?;
					ledger.charge_work(work)?;
				}
			}
		}
		super::terminal::charge_graph(nodes, blocks, ledger)?;
		let scratch = u64::try_from(bytes)
			.map_err(|_| Error::StorageLimit)?
			.checked_add(self.provenance.step_bytes()?)
			.ok_or(Error::StorageLimit)?;
		ledger.reserve(crate::BudgetCategory::Candidate, 0, scratch)
	}
}
