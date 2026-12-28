//! A publication carries historical claims only. Matching records against
//! its independently verified editions does not establish equivalence.
use super::{ArtifactError, Budget, Export, Invocation, Result, invalid, ssa};
use crate::{
	CompilationEvidence, FiniteSourceEvidence, PortableClaimEntry, structured::InputSpecialization,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Records {
	pub(super) publisher: ssa::SnapshotId,
	pub(super) previous: Vec<ssa::SnapshotId>,
	pub(super) claims: Vec<PortableClaimEntry>,
	pub(super) finite_sources: Vec<FiniteSourceEvidence>,
	pub(super) evidence: Vec<CompilationEvidence>,
	pub(super) specializations: Vec<InputSpecialization>,
}

fn inputs(p: &ssa::RoutineProgram) -> impl Iterator<Item = (&str, &ssa::Type)> {
	p.slots
		.iter()
		.filter(|slot| slot.region == p.entry && slot.interface == ssa::Interface::Input)
		.map(|slot| (slot.name.as_str(), &slot.ty))
}

impl Records {
	pub(super) fn from_publication(export: &Export<'_>, budget: &mut Budget) -> Result<Self> {
		let count = export
			.path
			.selected_steps()
			.len()
			.max(1)
			.checked_add(export.path.historical_claims().len())
			.ok_or(ArtifactError::Budget)?;
		budget.work(count)?;
		// Include the clone of prior history and overlapping growth as the new
		// selected steps are appended.
		budget.reserve(
			count
				.max(4)
				.checked_mul(size_of::<[PortableClaimEntry; 3]>())
				.ok_or(ArtifactError::Budget)?,
		)?;
		let added = export
			.embedded
			.len()
			.saturating_add(usize::from(export.whole.is_some()));
		budget.reserve(
			added
				.checked_mul(size_of::<FiniteSourceEvidence>())
				.ok_or(ArtifactError::Budget)?,
		)?;
		let mut reports = Vec::new();
		reports
			.try_reserve_exact(added.saturating_add(export.finite_sources.len()))
			.map_err(|_| ArtifactError::Budget)?;
		reports.extend_from_slice(export.finite_sources);
		for region in export
			.whole
			.into_iter()
			.map(crate::builder::WholeOrigin::input)
			.chain(export.embedded)
		{
			let graph = region.provenance();
			let sites = graph
				.node_count()
				.saturating_add(graph.edge_count())
				.saturating_add(graph.evidence().len())
				.saturating_add(region.instructions().len())
				.saturating_add(region.binding_storage().len());
			budget.work(sites)?;
			// Live graph, pending rewrite roots and per-node sets. Reserve only
			// report data here. Matrix allocations remain in the publication.
			let mut bytes = sites.checked_mul(1024).ok_or(ArtifactError::Budget)?;
			for instruction in region.instructions() {
				bytes = bytes.saturating_add(
					instruction
						.source()
						.map_or(0, |source| source.source().len()),
				);
				budget.work(instruction.angle_targets().len())?;
				for angle in instruction.angle_targets() {
					bytes = bytes.saturating_add(256);
					if let Some(value) = angle {
						bytes = bytes.saturating_add(coefficient_bytes(value));
					}
				}
			}
			budget.reserve(bytes.saturating_add(graph.retained_bytes()?))?;
			reports.push(FiniteSourceEvidence::capture(region)?);
		}
		let records = Self {
			publisher: export.source.verified().snapshot(),
			previous: export.publishers.to_vec(),
			claims: export.path.export_entries()?,
			finite_sources: reports,
			evidence: export.evidence.to_vec(),
			specializations: export.specializations.to_vec(),
		};
		records.admit(export.source, budget)?;
		Ok(records)
	}

	pub(super) fn admit(&self, source: &Invocation, budget: &mut Budget) -> Result<()> {
		budget.work(self.finite_sources.len())?;
		budget.work(self.evidence.len())?;
		budget.work(self.specializations.len())?;
		self.bindings(source, budget)?;
		for report in &self.finite_sources {
			report.admit(budget)?;
		}
		for record in &self.evidence {
			budget.structured(record)?;
		}
		Ok(())
	}

	fn bindings(&self, source: &Invocation, budget: &mut Budget) -> Result<()> {
		let mut fixed = BTreeMap::new();
		for record in &self.specializations {
			budget.work(record.bindings.len())?;
			record.validate()?;
			for binding in &record.bindings {
				if fixed.insert(binding.name.as_str(), &binding.ty).is_some() {
					return Err(invalid("input bound twice"));
				}
			}
		}
		let original = source.original().verified().program();
		let execution = source.verified().program();
		budget.work(original.slots.len().saturating_add(execution.slots.len()))?;
		let mut remaining = inputs(execution);
		for (name, ty) in inputs(original) {
			if let Some(bound) = fixed.remove(name) {
				if bound != ty {
					return Err(invalid("specialized input type"));
				}
			} else if remaining.next() != Some((name, ty)) {
				return Err(invalid("missing input binding"));
			}
		}
		if remaining.next().is_some() || !fixed.is_empty() {
			return Err(invalid("unmatched input binding"));
		}
		Ok(())
	}
}

fn coefficient_bytes(angle: &crate::BoundAngleTarget) -> usize {
	use crate::BoundAngleTarget::{AffinePi, DyadicRadians, RationalPi};
	use dashu_base::BitTest as _;
	let text = |v: &dashu_int::IBig| v.bit_len().div_ceil(3).saturating_add(2);
	match angle {
		DyadicRadians { .. } => 0,
		RationalPi {
			numerator,
			denominator,
		} => text(numerator).saturating_add(text(denominator)),
		AffinePi {
			radians_numerator,
			radians_denominator,
			pi_numerator,
			pi_denominator,
		} => [
			radians_numerator,
			radians_denominator,
			pi_numerator,
			pi_denominator,
		]
		.into_iter()
		.map(text)
		.fold(0, usize::saturating_add),
	}
}
