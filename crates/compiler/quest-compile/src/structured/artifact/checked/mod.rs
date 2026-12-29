//! Portable artifacts for checked routine publications.
mod proof;
mod records;
#[cfg(test)]
mod tests;
mod wire;

use super::{ArtifactError, ArtifactLimits, CompileLimits, Result, invalid, ssa};
use crate::{
	BoundRegion, CompilationEvidence, FiniteSourceEvidence, PortableProvenance,
	builder::WholeOrigin,
	structured::{source::Invocation, specialize::flat::InputSpecialization},
};
use quest_language::vm::direct::prepared::PreparedDispatch;
use records::Records;
use std::sync::Arc;

impl ArtifactLimits {
	fn bounded(self) -> CompileLimits {
		CompileLimits {
			storage_bytes: self.compile.storage_bytes.min(self.bytes),
			..self.compile
		}
	}
}

struct Budget(CompileLimits);

impl Budget {
	fn work(&mut self, count: usize) -> Result<()> {
		self.0.nodes = self
			.0
			.nodes
			.checked_sub(count)
			.ok_or(ArtifactError::Budget)?;
		Ok(())
	}

	const fn check(&self, count: usize) -> Result<()> {
		if count > self.0.storage_bytes {
			return Err(ArtifactError::Budget);
		}
		Ok(())
	}

	fn reserve(&mut self, count: usize) -> Result<()> {
		self.0.storage_bytes = self
			.0
			.storage_bytes
			.checked_sub(count)
			.ok_or(ArtifactError::Budget)?;
		Ok(())
	}
}

impl FiniteSourceEvidence {
	fn capture(region: &BoundRegion) -> Result<Self> {
		Self::encode(region, super::AngleData::target)
	}
}

struct Export<'a> {
	source: &'a Invocation,
	path: &'a PortableProvenance,
	dispatch: &'a PreparedDispatch,
	whole: Option<&'a WholeOrigin>,
	embedded: &'a [Arc<BoundRegion>],
	publishers: &'a [ssa::SnapshotId],
	finite_sources: &'a [FiniteSourceEvidence],
	evidence: &'a [CompilationEvidence],
	specializations: &'a [InputSpecialization],
}

impl<'a> Export<'a> {
	const fn new(
		source: &'a Invocation,
		path: &'a PortableProvenance,
		dispatch: &'a PreparedDispatch,
	) -> Self {
		Self {
			source,
			path,
			dispatch,
			whole: None,
			embedded: &[],
			publishers: &[],
			finite_sources: &[],
			evidence: &[],
			specializations: &[],
		}
	}

	fn admit(&self, limits: ArtifactLimits) -> Result<(Records, Budget)> {
		let mut budget = Budget(limits.bounded());
		let execution = self.source.verified();
		if !execution
			.runnable()
			.is_some_and(|entry| entry.owns(self.dispatch))
		{
			return Err(invalid("dispatch belongs to another publication"));
		}
		budget.reserve(self.dispatch.retained_bytes())?;
		let mut publication = self
			.source
			.publication(self.path)?
			.records(
				self.finite_sources,
				self.publishers,
				self.evidence,
				self.specializations,
			)?
			.embedded(self.embedded);
		if let Some(origin) = self.whole {
			publication = publication.whole(origin)?;
		}
		let (work, scratch) = publication.bounds();
		budget.work(work)?;
		budget.check(scratch)?;
		let retained = publication
			.measure(&mut quest_language::quantum::RetainedStorage::for_publication())?;
		budget.reserve(retained)?;
		budget.check(scratch)?;
		let extra = super::evidence_storage(&(
			self.finite_sources,
			self.publishers,
			self.evidence,
			self.specializations,
		))?;
		budget.reserve(extra)?;
		let records = Records::from_publication(self, &mut budget)?;
		budget.imported(self.source)?;
		Ok((records, budget))
	}
}

#[cfg(test)]
mod roundtrip;

use quest_language::{
	semantic::{ErrorKind, SemanticError},
	vm::{InterpreterLimits, RuntimeCause, direct::prepared::prepare_dispatch},
};

fn semantic(error: SemanticError) -> ArtifactError {
	if error.kind == ErrorKind::Resource {
		ArtifactError::Budget
	} else {
		invalid(error)
	}
}

impl Export<'_> {
	fn save(&self, limits: ArtifactLimits, version: u32) -> Result<String> {
		let (records, budget) = self.admit(limits)?;
		let (bytes, left) = self
			.source
			.original()
			.save_program(self.source.verified(), records.bindings(), budget.0)
			.map_err(semantic)?;
		wire::encode(bytes, records, limits, version, Budget(left))
	}
}

/// A fresh execution with no inherited live claim or prepared owner.
struct Loaded {
	source: Invocation,
	path: PortableProvenance,
	dispatch: PreparedDispatch,
	publishers: Vec<ssa::SnapshotId>,
	finite_sources: Vec<FiniteSourceEvidence>,
	evidence: Vec<CompilationEvidence>,
	specializations: Vec<InputSpecialization>,
	limits: CompileLimits,
}

fn load(encoded: &str, limits: ArtifactLimits, version: u32) -> Result<Loaded> {
	let decoded = wire::decode::<Records>(encoded, limits, version)?;
	let records = decoded.records;
	let (source, left) = Invocation::load_program(
		&decoded.bytes,
		records.bindings(),
		decoded.budget.0,
		crate::MatrixPolicy {
			max_bytes: limits.matrix_bytes,
		},
	)
	.map_err(semantic)?;
	let mut budget = Budget(left);
	let capacity = decoded.bytes.capacity();
	drop(decoded.bytes);
	budget.release(capacity);
	records.admit(&mut budget)?;
	budget.imported(&source)?;
	let mut publishers = records.previous;
	publishers
		.try_reserve_exact(1)
		.map_err(|_| ArtifactError::Budget)?;
	publishers.push(records.publisher);
	let owner = source.verified();
	let path = PortableProvenance::with_history(
		crate::OptimizerSnapshot::Structured(owner.snapshot()),
		records.claims,
	);
	let entry = owner
		.runnable()
		.ok_or_else(|| invalid("missing execution entry"))?;
	// Charge the static table, never the number of dynamic repetitions.
	let table = owner.program();
	budget.work(table.slots.len())?;
	budget.work(table.routines.len())?;
	budget.work(table.blocks.len())?;
	for block in &table.blocks {
		budget.work(block.instructions.len())?;
	}
	let dispatch = prepare_dispatch(
		entry,
		InterpreterLimits {
			storage_bytes: budget.0.storage_bytes,
			..InterpreterLimits::default()
		},
	)
	.map_err(|err| match err.cause {
		RuntimeCause::StorageLimit
		| RuntimeCause::Allocation
		| RuntimeCause::StepLimit
		| RuntimeCause::FrameLimit => ArtifactError::Budget,
		_ => invalid(err),
	})?;
	budget.work(dispatch.occurrences())?;
	Ok(Loaded {
		source,
		path,
		dispatch,
		publishers,
		finite_sources: records.finite_sources,
		evidence: records.evidence,
		specializations: records.specializations,
		limits: decoded.limits,
	})
}
