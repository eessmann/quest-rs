//! Re-establish certificate-to-history correspondence. This is structural
//! evidence only. No mathematical claim is imported with it.
use super::{Error, ProvenanceGraph, ProvenanceId, Result, invalid};
use crate::{
	quantum::{
		ProvenanceNode, RegionSnapshotId,
		evidence::{CompilationEvidence, EvidenceLocation, RecordedId},
	},
	ssa::storage::Budget,
};
use std::collections::{BTreeMap, BTreeSet};

// A shared record was decoded against an earlier graph. Check each
// reference against the interface and allocation bounds here too.
const fn belongs<T>(id: &RecordedId<T>, owner: u64, limit: usize) -> bool {
	id.owner == owner && id.index < limit
}

#[derive(Default)]
pub(super) struct Rewrites {
	roots: BTreeSet<ProvenanceId>,
	outputs: BTreeMap<usize, Option<ProvenanceId>>,
}

#[derive(Default)]
struct Pass {
	input: Option<RegionSnapshotId>,
	first: usize,
	allocation: Option<std::ops::Range<usize>>,
}

impl Rewrites {
	pub(super) fn read(budget: &mut Budget, graph: &ProvenanceGraph) -> Result<Self> {
		let mut checked = Self::default();
		let mut pass = Pass::default();
		for record in graph.evidence() {
			checked.append(budget, graph, record, &mut pass)?;
		}
		Ok(checked)
	}

	fn append(
		&mut self,
		budget: &mut Budget,
		graph: &ProvenanceGraph,
		record: &CompilationEvidence,
		pass: &mut Pass,
	) -> Result<()> {
		let EvidenceLocation::Finite {
			occurrence,
			targets,
			controls,
			outputs,
			input,
			output,
		} = &record.location
		else {
			return Err(invalid());
		};
		let ProvenanceNode::Rewrite([parent]) = graph.node(*output).map_err(|_| invalid())? else {
			return Err(Error::invalid("missing single-input certified rewrite"));
		};
		if !belongs(occurrence, graph.owner, graph.next_occurrence)
			|| targets.len() != 1
			|| outputs.len() != record.candidate.operations.len()
			|| self.roots.last().is_some_and(|last| last >= output)
			|| pass.input.is_some_and(|last| last > *input)
		{
			return Err(invalid());
		}
		if pass.input != Some(*input) {
			*pass = Pass {
				input: Some(*input),
				first: output.index(),
				allocation: None,
			};
		}
		if parent.index() >= pass.first
			|| pass
				.allocation
				.as_ref()
				.is_some_and(|ids| occurrence.index >= ids.start)
			|| (parent.index() < graph.source_count && parent.index() != occurrence.index)
		{
			return Err(invalid());
		}
		self.check(budget, graph, occurrence.index, *parent)?;
		budget.work(controls.len())?;
		let before = budget.0.storage_bytes;
		let mut wires = BTreeSet::new();
		for wire in targets.iter().chain(controls.iter().map(|c| &c.qubit)) {
			budget.tree_entry::<usize, ()>(wires.len())?;
			if !belongs(wire, graph.owner, graph.num_qubits) || !wires.insert(wire.index) {
				return Err(invalid());
			}
		}
		drop(wires);
		budget.0.storage_bytes = before;
		budget.tree_entry::<ProvenanceId, ()>(self.roots.len())?;
		self.roots.insert(*output);

		// A nonempty replacement keeps its first occurrence. Subsequent
		// outputs use fresh consecutive IDs within the same synthesis pass.
		budget.work(outputs.len())?;
		self.record(
			budget,
			occurrence.index,
			(!outputs.is_empty()).then_some(*output),
		)?;
		if let Some((first, fresh)) = outputs.split_first() {
			if first != occurrence {
				return Err(invalid());
			}
			for id in fresh {
				let range = pass.allocation.get_or_insert(id.index..id.index);
				if !belongs(id, graph.owner, graph.next_occurrence)
					|| range.end != id.index
					|| id.index < graph.source_count
					|| self
						.outputs
						.last_key_value()
						.is_some_and(|(&last, _)| last >= id.index)
				{
					return Err(invalid());
				}
				range.end = id.index.checked_add(1).ok_or_else(invalid)?;
				self.record(budget, id.index, Some(*output))?;
			}
		}
		Ok(())
	}

	fn record(&mut self, budget: &mut Budget, id: usize, root: Option<ProvenanceId>) -> Result<()> {
		if !self.outputs.contains_key(&id) {
			budget.tree_entry::<usize, Option<ProvenanceId>>(self.outputs.len())?;
		}
		self.outputs.insert(id, root);
		Ok(())
	}

	pub(super) fn check(
		&self,
		budget: &mut Budget,
		graph: &ProvenanceGraph,
		id: usize,
		current: ProvenanceId,
	) -> Result<()> {
		let expected = match self.outputs.get(&id) {
			Some(None) => return Err(Error::invalid("deleted certificate input")),
			Some(Some(root)) if *root == current => return Ok(()),
			_ if self.roots.contains(&current) => return Err(invalid()),
			Some(Some(root)) => *root,
			None => return Ok(()),
		};
		// Newer edits may have replaced a certified site. Visit each
		// possible ancestor once, in reverse append order.
		let before = budget.0.storage_bytes;
		budget.tree_entry::<ProvenanceId, ()>(0)?;
		let mut pending = BTreeSet::from([current]);
		let mut peak = 1;
		while let Some(next) = pending.pop_last() {
			budget.work(1)?;
			if let ProvenanceNode::Rewrite(inputs) = graph.node(next).map_err(|_| invalid())? {
				budget.work(inputs.len())?;
				for &parent in inputs {
					if parent == expected {
						drop(pending);
						budget.0.storage_bytes = before;
						return Ok(());
					}
					if parent > expected {
						if pending.len() == peak {
							budget.tree_entry::<ProvenanceId, ()>(peak)?;
							peak = peak.saturating_add(1);
						}
						pending.insert(parent);
					}
				}
			}
		}
		Err(Error::invalid("unrelated certificate output"))
	}
}
