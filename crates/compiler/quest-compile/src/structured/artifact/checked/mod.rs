//! Portable artifacts for checked routine publications.
mod proof;
mod records;
#[cfg(test)]
mod tests;

use super::{ArtifactError, ArtifactLimits, CompileLimits, Result, invalid, ssa};
use crate::{
	BoundRegion, CompilationEvidence, FiniteSourceEvidence, PortableProvenance,
	builder::WholeOrigin,
	structured::{InputSpecialization, source::Invocation},
};
use quest_language::vm::direct::prepared::PreparedDispatch;
use records::Records;
use std::sync::Arc;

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
		let mut budget = Budget(limits.compile);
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
		Ok((records, budget))
	}
}
