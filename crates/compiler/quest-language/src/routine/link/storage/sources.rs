//! Check every diagnostic against its own publication. Missing source text
//! is valid for coordinates supplied by the Rust compiler.
use super::{
	BTreeMap, Budget, Error, Linked, Result, RoutineId, SnapshotId, SourceId,
	VerifiedRoutineProgram,
};
use crate::{
	SourceSpan,
	semantic::template::Files,
	ssa::{RoutineBody, RoutineProgram},
};

fn invalid() -> Error {
	Error::invalid("unknown or inconsistent source origin")
}

fn spans(p: &RoutineProgram) -> impl Iterator<Item = (RoutineId, SourceSpan)> + '_ {
	let blocks = p.blocks.iter().enumerate().flat_map(|(i, b)| {
		p.source
			.get(i)
			.and_then(Option::as_ref)
			.into_iter()
			.flat_map(|s| &s.path)
			.flat_map(|part| &part.steps)
			.filter_map(|s| s.span)
			.chain(b.instructions.iter().filter_map(|s| s.span))
			.map(|s| (b.region, s))
	});
	let gates = p
		.routines
		.iter()
		.filter_map(|r| match &r.body {
			RoutineBody::Coherent(body) => Some((r.id, body)),
			RoutineBody::ControlFlow { .. } => None,
		})
		.flat_map(|(id, body)| {
			body.phase
				.iter()
				.filter_map(|x| x.span)
				.chain(body.instructions.iter().filter_map(|x| x.span))
				.map(move |s| (id, s))
		});
	blocks.chain(gates)
}

impl Linked {
	pub(crate) fn imported_owner(&self, row: RoutineId) -> Option<SnapshotId> {
		self.lineage
			.as_ref()?
			.origins
			.get(&row)
			.map(|origin| origin.0)
	}
	pub(crate) fn check_sources(
		&self,
		files: &Files,
		reserved: impl Iterator<Item = SourceId>,
		execution: &VerifiedRoutineProgram,
		budget: &mut Budget,
	) -> Result<()> {
		let mut scratch = Budget(budget.0);
		let imported = !self.declarations().is_empty();
		let mut expected = BTreeMap::new();
		let mut next = 0u64;
		for id in reserved {
			scratch.work(1)?;
			if self.source_origin(id) != Some((None, id)) {
				return Err(invalid());
			}
			insert(&mut expected, (None, id), id, &mut scratch)?;
		}
		for (row, span) in spans(self.verified.program()) {
			scratch.work(1)?;
			let emitted = span.source();
			let key = self.check_location(span, files)?;
			let owner = self.imported_owner(row);
			if owner != key.0 {
				return Err(invalid());
			}
			if insert(&mut expected, key, emitted, &mut scratch)? && owner.is_some() {
				// Caller IDs are reserved before imported sources are
				// assigned, including spans in otherwise unused definitions.
				while self.source_origin(SourceId::new(next)) == Some((None, SourceId::new(next))) {
					scratch.work(1)?;
					next = next.checked_add(1).ok_or_else(invalid)?;
				}
				if emitted != SourceId::new(next) {
					return Err(invalid());
				}
				next = next.checked_add(1).ok_or_else(invalid)?;
			}
		}
		if let Some(l) = &self.lineage {
			if imported && expected.len() != l.sources.len() {
				return Err(invalid());
			}
			for (&owner, file) in &l.files {
				scratch.work(1)?;
				if owner == self.verified.snapshot() {
					continue;
				}
				if file.reserved().is_empty()
					|| expected
						.range(
							(Some(owner), SourceId::new(0))
								..=(Some(owner), SourceId::new(u64::MAX)),
						)
						.next()
						.is_none()
				{
					return Err(invalid());
				}
			}
		}
		if execution.snapshot() != self.verified.snapshot() {
			for (_, span) in spans(execution.program()) {
				scratch.work(1)?;
				let key = self.check_location(span, files)?;
				if !expected.contains_key(&key) {
					return Err(invalid());
				}
			}
		}
		budget.0.nodes = scratch.0.nodes;
		Ok(())
	}

	fn check_location(&self, span: SourceSpan, caller: &Files) -> Result<Origin> {
		let (owner, id) = self.source_origin(span.source()).ok_or_else(invalid)?;
		let file = owner.map_or(Some(caller), |snapshot| self.files(snapshot));
		if let Some(source) = file.and_then(|f| f.sources().get(id)) {
			let local = SourceSpan::location(id, span.range()).map_err(|_| invalid())?;
			source.slice(local).map_err(|_| {
				Error::invalid("stored instruction span outside source text").at(Some(span))
			})?;
		}
		Ok((owner, id))
	}
}
type Origin = (Option<SnapshotId>, SourceId);

fn insert(
	map: &mut BTreeMap<Origin, SourceId>,
	key: Origin,
	id: SourceId,
	budget: &mut Budget,
) -> Result<bool> {
	if let Some(&old) = map.get(&key) {
		if old != id {
			return Err(invalid());
		}
		return Ok(false);
	}
	budget.tree_entry::<Origin, SourceId>(map.len())?;
	map.insert(key, id);
	Ok(true)
}
