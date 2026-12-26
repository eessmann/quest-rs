//! Finite-source provenance and recertified local compilation evidence records.
use super::{AngleData, ArtifactError, ArtifactLimits, Result, invalid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FiniteSourceEvidence {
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
	pub(super) fn encode(region: &crate::BoundRegion) -> Result<Self> {
		let mut history = Vec::new();
		let mut seen = BTreeSet::new();
		let mut pending = region
			.instructions()
			.iter()
			.map(quest_language::quantum::Instruction::provenance)
			.collect::<Vec<_>>();
		while let Some(id) = pending.pop() {
			if !seen.insert(id) {
				continue;
			}
			let (source, inputs) = match region.provenance().node(id)? {
				crate::ProvenanceNode::Source(id) => (Some((id.owner(), id.index())), Vec::new()),
				crate::ProvenanceNode::Rewrite(inputs) => {
					pending.extend_from_slice(inputs);
					(None, inputs.to_vec())
				}
			};
			history.push(HistoryEvidence { id, source, inputs });
		}
		Ok(Self {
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
						.map(|a| a.as_ref().map(AngleData::target))
						.collect(),
				})
				.collect(),
			history,
			certificates: region
				.provenance()
				.evidence()
				.iter()
				.map(|record| record.as_ref().clone())
				.collect(),
		})
	}
	pub(super) fn validate(&self) -> Result<()> {
		if self
			.bindings
			.iter()
			.any(|(_, _, v)| !f64::from_bits(*v).is_finite())
		{
			return Err(invalid("nonfinite original binding"));
		}
		let nodes = self.history.iter().map(|h| &h.id).collect::<BTreeSet<_>>();
		if nodes.len() != self.history.len() {
			return Err(invalid("duplicate provenance identity"));
		}
		let mut degrees = BTreeMap::new();
		let mut users: BTreeMap<&crate::ProvenanceId, Vec<&crate::ProvenanceId>> = BTreeMap::new();
		let mut queue = std::collections::VecDeque::new();
		for h in &self.history {
			if h.source.is_some() && !h.inputs.is_empty() {
				return Err(invalid("source provenance inputs"));
			}
			degrees.insert(&h.id, h.inputs.len());
			if h.inputs.is_empty() {
				queue.push_back(&h.id);
			}
			for input in &h.inputs {
				if !nodes.contains(input) {
					return Err(invalid("missing provenance input"));
				}
				users.entry(input).or_default().push(&h.id);
			}
		}
		let mut visited = 0usize;
		while let Some(id) = queue.pop_front() {
			visited = visited.saturating_add(1);
			if let Some(next) = users.get(id) {
				for user in next {
					let degree = degrees
						.get_mut(user)
						.ok_or_else(|| invalid("provenance degree"))?;
					*degree = degree
						.checked_sub(1)
						.ok_or_else(|| invalid("provenance edge"))?;
					if *degree == 0 {
						queue.push_back(user);
					}
				}
			}
		}
		if visited != nodes.len() {
			return Err(invalid("cyclic provenance"));
		}
		for item in &self.occurrences {
			if !nodes.contains(&item.provenance)
				|| item.source.as_ref().is_some_and(|(_, a, b)| a > b)
			{
				return Err(invalid("invalid occurrence provenance"));
			}
			for angle in item.targets.iter().flatten() {
				angle.angle()?;
			}
		}
		Ok(())
	}
}

pub use quest_language::quantum::evidence::{CompilationEvidence, EvidenceScope};
pub(super) fn validate_evidence(
	evidence: &CompilationEvidence,
	limits: ArtifactLimits,
) -> Result<()> {
	if evidence.version != 3 {
		return Err(ArtifactError::Incompatible);
	}
	let mut policy = evidence.limits;
	policy.bytes = policy.bytes.min(limits.bytes);
	policy.gates = policy.gates.min(limits.compile.nodes);
	policy.taylor_terms = policy.taylor_terms.min(4096);
	policy.qubits = policy.qubits.min(1);
	policy.coefficient_bits = policy.coefficient_bits.min(16384);
	policy.precision_bits = policy.precision_bits.min(4096);
	quest_math::certify_rotation(
		&evidence.candidate,
		&evidence.target,
		evidence.epsilon_bits,
		policy,
	)
	.map_err(invalid)?;
	Ok(())
}
