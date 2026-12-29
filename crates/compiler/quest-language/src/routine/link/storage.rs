//! Preserve declaration aliases and diagnostic source origins. The stream
//! names imported publications in order of first use, never by process ID.
mod caller;
mod closure;
mod sources;
use super::{
	Arc, BTreeMap, Lineage, Linked, Result, RoutineId, SemanticError as Error, SnapshotId,
	SourceId, VerifiedRoutineProgram, history,
};
use crate::{
	semantic::stored::{FileOrdinals, FilePool},
	ssa::{
		ProgramId,
		storage::{Budget, Reader, Writer, bytes, fresh_origin},
	},
};

impl Linked {
	pub(crate) fn write_origins(
		&self,
		w: &mut Writer<'_, Vec<u8>>,
		files: &mut FileOrdinals,
	) -> Result<()> {
		w.list(self.declarations(), |w, id| {
			w.index(id.index())?;
			w.kind(
				self.verified
					.program()
					.routine(*id)
					.ok_or_else(invalid)?
					.kind,
			)
		})?;
		if self.declarations().is_empty() {
			return self.write_histories(w);
		}
		let lineage = self.lineage.as_ref().ok_or_else(invalid)?;
		w.count(lineage.procedures.len())?;
		for (&index, &repeat) in &lineage.procedures {
			w.index(index)?;
			w.index(repeat.get())?;
		}
		let mut owners = BTreeMap::new();
		w.count(lineage.origins.len())?;
		for (&id, &(snapshot, _)) in &lineage.origins {
			w.index(id.index())?;
			if let Some(&ordinal) = owners.get(&snapshot) {
				w.index(ordinal)?;
			} else {
				let ordinal = owners.len();
				w.budget.tree_entry::<SnapshotId, usize>(ordinal)?;
				owners.insert(snapshot, ordinal);
				w.index(ordinal)?;
				w.optional(lineage.files.get(&snapshot), |w, f| files.write(w, f))?;
			}
		}
		w.count(lineage.sources.len())?;
		for (&emitted, &(owner, source)) in &lineage.sources {
			w.word(emitted.value())?;
			w.optional(owner, |w, s| w.index(*owners.get(&s).ok_or_else(invalid)?))?;
			w.word(source.value())?;
			// An absent source can be genuine. Record the association with
			// text or Rust coordinates separately from its numeric ID.
			w.optional(association(lineage, owner, source), Writer::index)?;
		}
		self.write_histories(w)
	}
}

fn association(lineage: &Lineage, owner: Option<SnapshotId>, source: SourceId) -> Option<usize> {
	lineage
		.files
		.get(&owner?)?
		.reserved()
		.binary_search(&source)
		.ok()
}

fn invalid() -> Error {
	Error::invalid("invalid imported definition origin")
}

#[expect(
	clippy::redundant_pub_crate,
	reason = "keep the stored authority crate-private even if the enclosing module is exported"
)]
pub(crate) struct Pending {
	declarations: Vec<RoutineId>,
	lineage: Lineage,
	histories: history::Pending,
	charge: usize,
}

impl Pending {
	pub(crate) fn read(
		r: &mut Reader<'_>,
		files: &mut FilePool,
		row: impl Fn(usize) -> Result<(RoutineId, super::RoutineKind)>,
	) -> Result<Self> {
		let before = r.budget.0.storage_bytes;
		let prior = files.live_bytes()?;
		let declarations = r.list(9, |r| {
			let (id, kind) = row(r.index()?)?;
			if kind != r.kind()? {
				return Err(Error::invalid("stored declaration kind changed"));
			}
			Ok(id)
		})?;
		let mut lineage = Lineage::default();
		let mut owners = Vec::new();
		if !declarations.is_empty() {
			for _ in 0..r.count(16)? {
				let key = r.index()?;
				let count = super::RepeatCount::ONE.checked_mul(r.index()?)?;
				if count == super::RepeatCount::ONE
					|| lineage
						.procedures
						.last_key_value()
						.is_some_and(|(&prior, _)| prior >= key)
				{
					return Err(Error::invalid("invalid procedure view"));
				}
				r.budget
					.tree_entry::<usize, super::RepeatCount>(lineage.procedures.len())?;
				lineage.procedures.insert(key, count);
			}
			for _ in 0..r.count(16)? {
				let (row, _) = row(r.index()?)?;
				let ordinal = r.index()?;
				if ordinal == owners.len() {
					r.budget.grow(&mut owners, 1)?;
					let owner = fresh_origin()?;
					if let Some(file) = r.optional(|r| files.read(r))? {
						r.budget
							.tree_entry::<SnapshotId, Arc<super::Files>>(lineage.files.len())?;
						lineage.files.insert(owner.0, file);
					}
					owners.push(owner);
				}
				let &(snapshot, program) = owners.get(ordinal).ok_or_else(invalid)?;
				if lineage
					.origins
					.last_key_value()
					.is_some_and(|(&last, _)| row <= last)
				{
					return Err(invalid());
				}
				r.budget
					.tree_entry::<RoutineId, (SnapshotId, RoutineId)>(lineage.origins.len())?;
				// The linker has already combined aliases. One fresh definition
				// identity per row preserves precisely this equivalence relation.
				lineage
					.origins
					.insert(row, (snapshot, RoutineId::new(program, row.index())));
			}
			for _ in 0..r.count(18)? {
				let emitted = SourceId::new(r.word()?);
				let owner = r.optional(|r| {
					owners
						.get(r.index()?)
						.map(|value| value.0)
						.ok_or_else(invalid)
				})?;
				let source = SourceId::new(r.word()?);
				if lineage
					.sources
					.last_key_value()
					.is_some_and(|(&last, _)| emitted <= last)
					|| (owner.is_none() && source != emitted)
					|| r.optional(Reader::index)? != association(&lineage, owner, source)
				{
					return Err(Error::invalid("invalid imported source order"));
				}
				r.budget
					.tree_entry::<SourceId, (Option<SnapshotId>, SourceId)>(
						lineage.sources.len(),
					)?;
				lineage.sources.insert(emitted, (owner, source));
			}
		}
		let scratch = bytes::<(SnapshotId, ProgramId)>(owners.capacity())?;
		drop(owners);
		r.budget.release(scratch);
		// The pool retains the files separately and drops its index before
		// verification. Neither allocation belongs to the pending lineage.
		let pool_growth = files
			.live_bytes()?
			.checked_sub(prior)
			.ok_or_else(|| Error::budget("file pool storage"))?;
		let charge = before
			.checked_sub(r.budget.0.storage_bytes)
			.and_then(|total| total.checked_sub(pool_growth))
			.ok_or_else(|| Error::budget("source storage"))?;
		let histories = history::Pending::read(r)?;
		Ok(Self {
			declarations,
			lineage,
			histories,
			charge,
		})
	}

	pub(crate) fn charge(&self) -> Result<usize> {
		super::sum([self.charge, self.histories.charge()])
	}

	pub(crate) fn bind(
		mut self,
		verified: VerifiedRoutineProgram,
		budget: &mut Budget,
	) -> Result<Linked> {
		if !self.declarations.is_empty() {
			self.closure(verified.program(), budget)?;
		}
		let (bound, left) = self.histories.bind(
			&verified,
			|id| self.lineage.origins.contains_key(&id),
			budget.0,
		)?;
		budget.0 = left;
		if self.declarations.is_empty() {
			return Ok(Linked::local(verified));
		}
		self.lineage.histories = bound;
		self.lineage.declarations = self.declarations;
		Ok(Linked {
			verified,
			lineage: Some(Arc::new(self.lineage)),
		})
	}
}
