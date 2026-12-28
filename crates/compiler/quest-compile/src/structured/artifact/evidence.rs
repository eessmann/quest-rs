//! Finite-source provenance and recertified local compilation evidence records.
use super::{AngleData, ArtifactError, ArtifactLimits, Result, invalid};
use crate::{EvidenceLocation, ProvenanceId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FiniteSourceEvidence {
	/// Original builder owner, including when all instructions have been removed.
	pub owner: u64,
	pub num_qubits: usize,
	pub parameter_count: usize,
	/// Exclusive occurrence limit before rewrites.
	pub source_count: usize,
	/// Exclusive occurrence limit after allocating all replacements.
	pub next_occurrence: usize,
	/// Full provenance graph length. Only reachable nodes are stored below.
	pub node_count: usize,
	pub ideal_snapshot: crate::RegionSnapshotId,
	pub bound_snapshot: crate::BoundSnapshotId,
	pub bindings: Vec<(u64, usize, u64)>,
	pub occurrences: Vec<OccurrenceEvidence>,
	pub history: Vec<HistoryEvidence>,
	pub certificates: Vec<CompilationEvidence>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OccurrenceEvidence {
	pub owner: u64,
	pub index: usize,
	pub provenance: crate::ProvenanceId,
	pub source: Option<(String, usize, usize)>,
	pub targets: Vec<Option<AngleData>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEvidence {
	pub id: crate::ProvenanceId,
	pub source: Option<(u64, usize)>,
	pub inputs: Vec<crate::ProvenanceId>,
}

impl FiniteSourceEvidence {
	pub(super) fn encode(
		region: &crate::BoundRegion,
		describe: fn(&crate::BoundAngleTarget) -> AngleData,
	) -> Result<Self> {
		let graph = region.provenance();
		let mut history = Vec::new();
		let mut seen = BTreeSet::new();
		let mut pending = region
			.instructions()
			.iter()
			.map(quest_language::quantum::Instruction::provenance)
			.collect::<Vec<_>>();
		// A later rewrite can delete all outputs of a certified step.
		for certificate in graph.evidence() {
			let EvidenceLocation::Finite { output, .. } = certificate.location else {
				return Err(invalid("structured certificate in finite history"));
			};
			pending.push(output);
		}
		while let Some(id) = pending.pop() {
			if !seen.insert(id) {
				continue;
			}
			let (source, inputs) = match graph.node(id)? {
				crate::ProvenanceNode::Source(id) => (Some((id.owner(), id.index())), Vec::new()),
				crate::ProvenanceNode::Rewrite(inputs) => {
					pending.extend_from_slice(inputs);
					(None, inputs.to_vec())
				}
			};
			history.push(HistoryEvidence { id, source, inputs });
		}
		Ok(Self {
			owner: graph.owner(),
			num_qubits: region.num_qubits(),
			parameter_count: graph.parameter_count(),
			source_count: graph.source_count(),
			next_occurrence: graph.next_occurrence(),
			node_count: graph.node_count(),
			ideal_snapshot: region.source_snapshot_id(),
			bound_snapshot: region.snapshot_id(),
			bindings: region
				.binding_storage()
				.iter()
				.map(|(id, value)| (id.owner(), id.index(), value.to_bits()))
				.collect(),
			occurrences: region
				.instructions()
				.iter()
				.map(|i| OccurrenceEvidence {
					owner: i.id().owner(),
					index: i.id().index(),
					provenance: i.provenance(),
					source: i
						.source()
						.map(|s| (s.source().to_owned(), s.range().start, s.range().end)),
					targets: i
						.angle_targets()
						.iter()
						.map(|a| a.as_ref().map(describe))
						.collect(),
				})
				.collect(),
			history,
			certificates: graph
				.evidence()
				.iter()
				.map(|record| record.as_ref().clone())
				.collect(),
		})
	}

	const fn owns_occurrence(&self, owner: u64, index: usize) -> bool {
		owner == self.owner && index < self.next_occurrence
	}

	pub(super) fn validate(
		&self,
		limits: crate::CompileLimits,
		mut visits: usize,
	) -> Result<usize> {
		if self.num_qubits > limits.qubits
			|| self.history.len() > limits.nodes
			|| self.occurrences.len() > limits.nodes
			|| self.bindings.len() > limits.nodes
		{
			return Err(ArtifactError::Budget);
		}
		if !(1..u64::MAX).contains(&self.owner)
			|| !(1..u64::MAX).contains(&self.ideal_snapshot.value())
			|| !(1..u64::MAX).contains(&self.bound_snapshot.value())
			|| self.num_qubits == 0
			|| self.source_count > self.next_occurrence
			|| self.source_count > self.node_count
		{
			return Err(invalid("inconsistent finite allocation ranges"));
		}
		// Binding stores one value per original parameter in index order.
		if self.bindings.len() != self.parameter_count
			|| self
				.bindings
				.iter()
				.enumerate()
				.any(|(expected, &(owner, index, bits))| {
					owner != self.owner || index != expected || !f64::from_bits(bits).is_finite()
				}) {
			return Err(invalid("invalid original binding"));
		}
		// Index the stored subset only. Neither range bound is an allocation size.
		let mut nodes = BTreeMap::new();
		for node in &self.history {
			let index = node.id.index();
			let source = (index < self.source_count).then_some((self.owner, index));
			if index >= self.node_count
				|| node.source != source
				|| (source.is_some() && !node.inputs.is_empty())
				|| nodes.insert(index, node).is_some()
			{
				return Err(invalid("inconsistent provenance node"));
			}
		}
		// Nodes are appended after their inputs, so checking each edge also rules out cycles.
		let mut referenced = BTreeSet::new();
		// Every omitted node also consumed a distinct increasing u64
		// identity. Allocations outside this graph can only increase
		// the difference between identity and local index.
		let invalid_id = || invalid("invalid provenance identity");
		let mut offset = 1;
		for node in nodes.values() {
			let index = u64::try_from(node.id.index()).map_err(|_| invalid_id())?;
			offset = node
				.id
				.identity()
				.checked_sub(index)
				.filter(|n| *n >= offset)
				.ok_or_else(invalid_id)?;
			for input in &node.inputs {
				if input.index() >= node.id.index()
					|| nodes
						.get(&input.index())
						.is_none_or(|parent| parent.id != *input)
				{
					return Err(invalid("invalid provenance input"));
				}
				referenced.insert(input.index());
			}
		}
		// NEXT_NODE never issues u64::MAX, even for an omitted tail.
		let count = u64::try_from(self.node_count).map_err(|_| invalid_id())?;
		count.checked_add(offset).ok_or_else(invalid_id)?;
		let certified = self.validate_certificates(&nodes, &mut visits)?;
		referenced.extend(certified.roots.iter().map(|root| root.index()));
		let mut occurrences = BTreeSet::new();
		for item in &self.occurrences {
			if !self.owns_occurrence(item.owner, item.index) || !occurrences.insert(item.index) {
				return Err(invalid("invalid finite occurrence"));
			}
			if nodes.get(&item.provenance.index()).is_none_or(|node| {
				node.id != item.provenance
					|| node.source.is_some_and(|(_, index)| index != item.index)
			}) || item.source.as_ref().is_some_and(|(_, a, b)| a > b)
			{
				return Err(invalid("invalid occurrence provenance"));
			}
			certified.check_occurrence(item.index, item.provenance, &nodes, &mut visits)?;
			referenced.insert(item.provenance.index());
			for angle in item.targets.iter().flatten() {
				angle.angle()?;
			}
		}
		// With all edges pointing backwards, every unreferenced node would be
		// the root of a component detached from both instructions and certificates.
		if referenced.len() != nodes.len() {
			return Err(invalid("unreferenced provenance node"));
		}
		Ok(visits)
	}

	fn validate_certificates(
		&self,
		nodes: &HistoryNodes<'_>,
		visits: &mut usize,
	) -> Result<CertifiedOutputs> {
		let mut certified = CertifiedOutputs::default();
		let mut snapshot = None;
		let mut first_rewrite = 0;
		let mut allocated = None::<std::ops::Range<usize>>;
		for certificate in &self.certificates {
			let EvidenceLocation::Finite {
				occurrence,
				targets,
				controls,
				outputs,
				input,
				output,
			} = &certificate.location
			else {
				return Err(invalid("structured certificate in finite history"));
			};
			let rewrite = nodes
				.get(&output.index())
				.filter(|node| node.id == *output)
				.ok_or_else(|| invalid("missing certified rewrite"))?;
			let [parent] = rewrite.inputs.as_slice() else {
				return Err(invalid("expected one rotation input"));
			};
			// Every rotation in a pass reads the same immutable snapshot.
			// Only a later pass can consume a replacement from this one.
			if snapshot != Some(input) {
				if snapshot.is_some_and(|prior| prior > input) || *input >= self.ideal_snapshot {
					return Err(invalid("out-of-order certificate input snapshot"));
				}
				snapshot = Some(input);
				first_rewrite = output.index();
				allocated = None;
			}
			if input.value() == 0
				|| parent.index() >= first_rewrite
				|| allocated
					.as_ref()
					.is_some_and(|ids| occurrence.index >= ids.start)
				|| !self.owns_occurrence(occurrence.owner, occurrence.index)
				|| (parent.index() < self.source_count && occurrence.index != parent.index())
			{
				return Err(invalid("invalid certified input"));
			}
			certified.check_occurrence(occurrence.index, *parent, nodes, visits)?;
			let mut wires = BTreeSet::new();
			if targets.len() != 1
				|| targets
					.iter()
					.chain(controls.iter().map(|c| &c.qubit))
					.any(|q| {
						let in_bounds = q.index < self.num_qubits;
						q.owner != self.owner || !in_bounds || !wires.insert(q.index)
					}) {
				return Err(invalid("invalid certified wires"));
			}
			if outputs.len() != certificate.candidate.operations.len() {
				return Err(invalid("invalid certified outputs"));
			}
			// An empty replacement consumes its input. Otherwise the first output
			// reuses it, followed by one contiguous allocation from the same owner.
			if let Some((first, fresh)) = outputs.split_first() {
				if first != occurrence {
					return Err(invalid("invalid certified first output"));
				}
				if let Some(start) = fresh.first().map(|id| id.index) {
					// One synthesis pass allocates all fresh IDs consecutively.
					// Other passes may allocate IDs between input snapshots.
					let ids = allocated.get_or_insert(start..start);
					if start != ids.end
						|| start < self.source_count
						|| start <= occurrence.index
						|| certified
							.by_id
							.last_key_value()
							.is_some_and(|(&last, _)| start <= last)
						|| fresh.iter().enumerate().any(|(offset, id)| {
							!self.owns_occurrence(id.owner, id.index)
								|| start.checked_add(offset) != Some(id.index)
						}) {
						return Err(invalid("invalid certified allocation"));
					}
					ids.end = start
						.checked_add(fresh.len())
						.ok_or_else(|| invalid("certified allocation overflow"))?;
				}
			}
			if certified.roots.last().is_some_and(|prior| prior >= output) {
				return Err(invalid("out-of-order certified rewrite"));
			}
			certified.roots.insert(*output);
			if outputs.is_empty() {
				certified.by_id.insert(occurrence.index, None);
			}
			for id in outputs {
				certified.by_id.insert(id.index, Some(*output));
			}
		}
		Ok(certified)
	}
}

type HistoryNodes<'a> = BTreeMap<usize, &'a HistoryEvidence>;

#[derive(Default)]
struct CertifiedOutputs {
	roots: BTreeSet<ProvenanceId>,
	// None marks an input consumed without a replacement.
	by_id: BTreeMap<usize, Option<ProvenanceId>>,
}

impl CertifiedOutputs {
	fn check_occurrence(
		&self,
		index: usize,
		provenance: ProvenanceId,
		nodes: &HistoryNodes<'_>,
		visits: &mut usize,
	) -> Result<()> {
		let root = match self.by_id.get(&index) {
			Some(None) => return Err(invalid("deleted certified input")),
			Some(Some(root)) if *root == provenance => return Ok(()),
			_ if self.roots.contains(&provenance) => {
				return Err(invalid("unrecorded certified output"));
			}
			Some(Some(root)) => root,
			None => return Ok(()),
		};
		// Exact and linear rewrites may retain an ID with new provenance.
		// Follow only stored edges backwards, visiting shared parents once.
		let mut pending = BTreeSet::from([provenance]);
		while let Some(id) = pending.pop_last() {
			let node = nodes
				.get(&id.index())
				.ok_or_else(|| invalid("missing provenance"))?;
			*visits = visits
				.checked_sub(node.inputs.len().saturating_add(1))
				.ok_or(ArtifactError::Budget)?;
			for input in &node.inputs {
				if input == root {
					return Ok(());
				}
				if input.index() > root.index() {
					pending.insert(*input);
				}
			}
		}
		Err(invalid("unrelated certified output provenance"))
	}
}

pub use quest_language::quantum::evidence::{CompilationEvidence, EvidenceScope};
pub(super) fn validate_evidence(
	evidence: &CompilationEvidence,
	limits: ArtifactLimits,
) -> Result<()> {
	replay(evidence, limits).map(|_| ()).map_err(invalid)
}
pub(super) fn replay(
	evidence: &CompilationEvidence,
	limits: ArtifactLimits,
) -> quest_math::Result<(quest_math::ApproxCertificate, quest_math::Limits)> {
	let mut policy = evidence.limits;
	policy.bytes = policy.bytes.min(limits.bytes);
	policy.gates = policy.gates.min(limits.compile.nodes);
	policy.taylor_terms = policy.taylor_terms.min(4096);
	policy.qubits = policy.qubits.min(1);
	policy.coefficient_bits = policy.coefficient_bits.min(16384);
	policy.precision_bits = policy.precision_bits.min(4096);
	let certificate = quest_math::certify_rotation(
		&evidence.candidate,
		&evidence.target,
		evidence.epsilon_bits,
		policy,
	)?;
	policy.qubits = evidence.limits.qubits.min(4);
	Ok((certificate, policy))
}
