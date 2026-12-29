//! Imported finite definitions on the original, independently verified table.
#[cfg(test)]
mod tests;

use super::{
	CompileLimits, FiniteHistory, Linked, Result, RoutineId, SemanticError as Error,
	VerifiedRoutineProgram,
};
use crate::{
	quantum::evidence::CompilationEvidence,
	routine::finite::storage::{Ordinals, Pool, Record},
	semantic::retained::sum,
	ssa::storage::{Budget, Output, Reader, Writer, bytes},
};
use std::{collections::BTreeMap, sync::Arc};

type Histories = BTreeMap<RoutineId, Arc<FiniteHistory>>;

impl Linked {
	pub(crate) fn lineage(&self) -> Option<&super::Lineage> {
		self.lineage.as_deref()
	}
}

impl super::Lineage {
	// Reload assigns fresh identities to the original rows. Preserve their
	// sharing by owner and the position in this linked table.
	pub(in crate::routine) fn origins(
		&self,
	) -> impl ExactSizeIterator<Item = (usize, super::SnapshotId)> {
		self.origins
			.iter()
			.map(|(row, &(owner, _))| (row.index(), owner))
	}

	pub(in crate::routine) fn contribute(
		&self,
		w: &mut Writer<'_, impl Output>,
		histories: &mut Ordinals,
	) -> Result<()> {
		w.list(&self.declarations, |w, id| w.index(id.index()))?;
		w.count(self.procedures.len())?;
		for (&index, &count) in &self.procedures {
			w.index(index)?;
			w.index(count.get())?;
		}
		w.count(self.histories.len())?;
		for (id, history) in &self.histories {
			w.index(id.index())?;
			histories.history(w, history)?;
		}
		Ok(())
	}
}

impl Linked {
	/// Iterate the original table’s finite evidence, even for empty schedules.
	pub(crate) fn finite_certificates(
		&self,
	) -> impl Iterator<Item = (RoutineId, &[Arc<CompilationEvidence>])> {
		self.lineage.iter().flat_map(|lineage| {
			lineage
				.histories
				.iter()
				.map(|(&id, h)| (id, h.certificates()))
		})
	}

	pub(crate) fn write_histories(&self, w: &mut Writer<'_, Vec<u8>>) -> Result<()> {
		let mut pool = Ordinals::default();
		let rows = &self.verified.program().routines;
		w.count(rows.len())?;
		for row in rows {
			w.index(row.id.index())?;
			let history = self.lineage.as_ref().and_then(|l| l.histories.get(&row.id));
			w.optional(history, |w, h| pool.write(w, h, row))?;
		}
		Ok(())
	}
}

/// Unattached finite records. Their ordinals can only select rows of a
/// separately verified original with the matching imported closure.
pub struct Pending {
	rows: Vec<Option<Record>>,
	charge: usize,
	scratch: usize,
}

impl Pending {
	pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self> {
		let before = r.budget.0.storage_bytes;
		let mut pool = Pool::default();
		let mut position = 0usize;
		let rows = r.list(9, |r| {
			if r.index()? != position {
				return Err(Error::invalid("out-of-order finite definition"));
			}
			position = position
				.checked_add(1)
				.ok_or_else(|| Error::budget("definition index"))?;
			r.optional(|r| pool.read(r))
		})?;
		// Exchange the provisional charge for the actual owners plus the
		// records needed to check association with the verified table.
		r.budget.work(rows.len())?;
		let mut scratch = bytes::<Option<Record>>(rows.capacity())?;
		for record in rows.iter().flatten() {
			scratch = sum([scratch, record.scratch()?])?;
		}
		let charge = sum([scratch, pool.retained(&mut r.budget)?])?;
		drop(pool);
		r.budget.0.storage_bytes = before;
		r.budget.reserve(charge)?;
		Ok(Self {
			rows,
			charge,
			scratch,
		})
	}

	/// Reserve across `Reader::finish` before verifying either table.
	pub(crate) const fn charge(&self) -> usize {
		self.charge
	}

	/// Limits already exclude all surviving owners and the pending charge.
	pub(crate) fn bind(
		self,
		original: &VerifiedRoutineProgram,
		imported: impl Fn(RoutineId) -> bool,
		limits: CompileLimits,
	) -> Result<(Histories, CompileLimits)> {
		let mut budget = Budget(limits);
		let rows = &original.program().routines;
		if self.rows.len() != rows.len() {
			return Err(Error::invalid("incomplete finite definition manifest"));
		}
		budget.work(rows.len())?;
		let mut histories = Histories::new();
		for (row, record) in rows.iter().zip(self.rows) {
			let Some(record) = record else { continue };
			if !imported(row.id) {
				return Err(Error::invalid("finite history on local definition"));
			}
			let history = record.bind(&mut budget, row)?;
			budget.tree_entry::<RoutineId, Arc<FiniteHistory>>(histories.len())?;
			histories.insert(row.id, history);
		}
		budget.release(self.scratch);
		Ok((histories, budget.0))
	}
}
