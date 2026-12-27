//! Admitted finite quantum region with dependency graph, Kahn scheduling, and parameter binding.
use super::{
	BoundRegion, DependencyEdge, DependencyKind, ProgramLimits, QuantumRegionBuilder,
	RegionSnapshotId, UnitaryCircuit, fresh_bound_snapshot_id, fresh_snapshot_id,
	snapshot::add_retained,
};
use crate::{
	angle::ParameterId,
	quantum::{
		BitId, Error, Instruction, OccurrenceId, ProvenanceGraph, ProvenanceNode, QubitId, Result,
		RetainedStorage,
		model::{BitAccess, Occurrence, SemanticOperation, StoredOccurrence},
		storage::{StagedStorage, StorageUsage},
	},
};
use petgraph::{
	Direction,
	graph::{DiGraph, Edge, Node, NodeIndex},
	visit::EdgeRef,
};
use std::{
	cmp::Reverse,
	collections::{BTreeMap, BTreeSet, BinaryHeap},
	mem::size_of,
	sync::Arc,
};

#[derive(Debug, Clone)]
pub struct QuantumRegion {
	storage: StorageUsage,
	pub(crate) owner: u64,
	snapshot_id: RegionSnapshotId,
	pub(crate) num_qubits: usize,
	pub(crate) num_bits: usize,
	pub(crate) parameters: Vec<String>,
	pub(crate) occurrences: Vec<Occurrence>,
	pub(crate) explicit_edges: Vec<(OccurrenceId, OccurrenceId)>,
	pub(crate) limits: ProgramLimits,
	pub(crate) provenance: Arc<ProvenanceGraph>,
	graph: DiGraph<OccurrenceId, DependencyKind, usize>,
	nodes: BTreeMap<OccurrenceId, NodeIndex<usize>>,
	schedule: Vec<OccurrenceId>,
}

/// A complete checked input map. Only its work and storage budget changes
/// while the schedule is bound, including when entering a conditional.
pub struct Bindings {
	owner: u64,
	values: BTreeMap<ParameterId, f64>,
	pub(crate) remaining: crate::semantic::CompileLimits,
}

impl Bindings {
	pub(super) fn new(
		scope: &ProvenanceGraph,
		limits: ProgramLimits,
		bindings: &[(ParameterId, f64)],
	) -> Result<Self> {
		let mut values = BTreeMap::new();
		for (id, value) in bindings {
			if id.owner != scope.owner()
				|| id.index >= scope.parameter_count()
				|| !value.is_finite()
				|| values.insert(*id, *value).is_some()
			{
				return Err(Error::Binding);
			}
		}
		if values.len() != scope.parameter_count() {
			return Err(Error::Binding);
		}
		Ok(Self {
			owner: scope.owner(),
			values,
			remaining: limits.compile,
		})
	}

	pub(in crate::quantum) const fn values(&self) -> &BTreeMap<ParameterId, f64> {
		&self.values
	}
	pub(crate) const fn for_owner(&self, owner: u64) -> Result<&BTreeMap<ParameterId, f64>> {
		if self.owner == owner {
			Ok(&self.values)
		} else {
			Err(Error::InvalidId)
		}
	}
}

/// A general admitted program, without exact-unitary privileges.
impl QuantumRegion {
	/// Distinct padded matrix bytes, including nested oracle and channel data.
	#[must_use]
	pub const fn matrix_bytes(&self) -> usize {
		self.storage.matrix_bytes
	}
	/// Conservative scratch for the identity indices in a retained storage walk.
	#[must_use]
	pub const fn storage_walk_bytes(&self) -> usize {
		self.storage.walk_bytes
	}
	/// Operation and payload visits in a fresh retained storage walk.
	#[must_use]
	pub const fn storage_walk_work(&self) -> usize {
		self.storage.walk_work
	}
	/// Conservative bind-work allowance derived from every original source DAG.
	/// # Errors
	/// Rejects work arithmetic overflow.
	pub fn binding_work_estimate(&self) -> Result<u64> {
		let count = u64::try_from(self.parameters.len())
			.map_err(|_| Error::Budget("binding work"))?
			.checked_add(
				u64::try_from(self.schedule.len()).map_err(|_| Error::Budget("binding work"))?,
			)
			.and_then(|count| count.checked_add(u64::try_from(self.graph.edge_count()).ok()?))
			.ok_or(Error::Budget("binding work"))?;
		let mut work = count.checked_mul(64).ok_or(Error::Budget("binding work"))?;
		for occurrence in &self.occurrences {
			work = work
				.checked_add(occurrence.operation.binding_work_estimate()?)
				.ok_or(Error::Budget("binding work"))?;
		}
		Ok(work)
	}
	/// Conservative live ideal-program bytes used for pre-bind reservation.
	/// # Errors
	/// Rejects size arithmetic overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		self.retained_bytes_with(&mut RetainedStorage::default())
	}
	/// Include metadata for this region and payloads new to the walk.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn retained_bytes_with(&self, storage: &mut RetainedStorage) -> Result<usize> {
		storage.measure(|walk| self.measure(walk))
	}
	fn measure(&self, storage: &mut StagedStorage<'_>) -> Result<usize> {
		let mut bytes = size_of::<Self>();
		add_retained(
			&mut bytes,
			self.parameters
				.capacity()
				.checked_mul(size_of::<String>())
				.ok_or(Error::Budget("ideal storage"))?,
		)?;
		for name in &self.parameters {
			add_retained(&mut bytes, name.capacity())?;
		}
		add_retained(
			&mut bytes,
			self.occurrences
				.capacity()
				.checked_mul(size_of::<Occurrence>())
				.ok_or(Error::Budget("ideal storage"))?,
		)?;
		for occurrence in &self.occurrences {
			add_retained(&mut bytes, occurrence.operation.measure(storage)?)?;
			if let Some(source) = &occurrence.source {
				add_retained(
					&mut bytes,
					source
						.source()
						.len()
						.checked_add(const { 3 * size_of::<usize>() })
						.ok_or(Error::Budget("ideal storage"))?,
				)?;
			}
		}
		add_retained(
			&mut bytes,
			self.explicit_edges
				.capacity()
				.checked_mul(size_of::<(OccurrenceId, OccurrenceId)>())
				.ok_or(Error::Budget("ideal storage"))?,
		)?;
		add_retained(
			&mut bytes,
			self.schedule
				.capacity()
				.checked_mul(size_of::<OccurrenceId>())
				.ok_or(Error::Budget("ideal storage"))?,
		)?;
		let (nodes, edges) = self.graph.capacity();
		add_retained(
			&mut bytes,
			nodes
				.checked_mul(size_of::<Node<OccurrenceId, usize>>())
				.ok_or(Error::Budget("ideal graph storage"))?,
		)?;
		add_retained(
			&mut bytes,
			edges
				.checked_mul(size_of::<Edge<DependencyKind, usize>>())
				.ok_or(Error::Budget("ideal graph storage"))?,
		)?;
		add_retained(
			&mut bytes,
			self.nodes
				.len()
				.checked_mul(
					const { size_of::<(OccurrenceId, NodeIndex<usize>)>() + 5 * size_of::<usize>() },
				)
				.ok_or(Error::Budget("ideal graph storage"))?,
		)?;
		add_retained(&mut bytes, self.provenance.retained_bytes()?)?;
		Ok(bytes)
	}
	#[must_use]
	pub const fn snapshot_id(&self) -> RegionSnapshotId {
		self.snapshot_id
	}
	#[must_use]
	pub fn dependency_count(&self) -> usize {
		self.graph.edge_count()
	}
	/// Borrowed graph order is converted into owned, typed mandatory edges.
	#[must_use]
	pub fn dependencies(&self) -> Vec<DependencyEdge> {
		// Scoring admits the edge copy alongside the depth walk. The graph
		// knows the exact count, so avoid spare capacity from iterator growth.
		let mut edges = Vec::with_capacity(self.graph.edge_count());
		edges.extend(self.graph.edge_references().filter_map(|edge| {
			Some(DependencyEdge {
				before: *self.graph.node_weight(edge.source())?,
				after: *self.graph.node_weight(edge.target())?,
				kind: *edge.weight(),
			})
		}));
		edges
	}
	#[must_use]
	pub fn provenance(&self) -> &ProvenanceGraph {
		&self.provenance
	}
	#[expect(
		clippy::too_many_arguments,
		reason = "Central reconstruction validates the graph, source history, resources, and occurrence identities together"
	)]
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn from_parts(
		owner: u64,
		num_qubits: usize,
		num_bits: usize,
		parameters: Vec<String>,
		occurrences: Vec<Occurrence>,
		explicit_edges: Vec<(OccurrenceId, OccurrenceId)>,
		limits: ProgramLimits,
		provenance: Arc<ProvenanceGraph>,
	) -> Result<Self> {
		provenance.check_interface(owner, num_qubits, num_bits, parameters.len())?;
		let mut validator = QuantumRegionBuilder::with_limits(num_qubits, num_bits, limits)?;
		validator.records.owner = owner;
		if parameters.iter().any(String::is_empty)
			|| parameters.iter().collect::<BTreeSet<_>>().len() != parameters.len()
		{
			return Err(Error::ParameterName);
		}
		validator.records.parameters.clone_from(&parameters);
		if occurrences.len() > limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		let mut ids = BTreeSet::new();
		let mut staged = validator.records.storage.stage();
		let mut bytes = 0usize;
		for occurrence in &occurrences {
			if !provenance.owns(occurrence.id) || !ids.insert(occurrence.id) {
				return Err(Error::InvalidId);
			}
			if let ProvenanceNode::Source(source) = provenance.node(occurrence.provenance)?
				&& source != occurrence.id
			{
				return Err(Error::InvalidId);
			}
			validator.validate_operation(&occurrence.operation, 0)?;
			add_retained(&mut bytes, occurrence.operation.measure(&mut staged)?)?;
		}
		let storage = staged.admit(limits.max_matrix_bytes)?;
		let metadata = bytes
			.checked_sub(storage.matrix_bytes)
			.ok_or(Error::Budget("region storage"))?;
		if !limits.fits_metadata(metadata) {
			return Err(Error::Budget("region storage"));
		}
		if provenance.retained_bytes()? > limits.max_provenance_bytes {
			return Err(Error::Budget("provenance storage"));
		}
		let Order {
			graph,
			nodes,
			schedule,
		} = Order::new(&occurrences, &explicit_edges, limits)?;
		Ok(Self {
			owner,
			storage,
			snapshot_id: fresh_snapshot_id()?,
			num_qubits,
			num_bits,
			parameters,
			occurrences,
			explicit_edges,
			limits,
			provenance,
			graph,
			nodes,
			schedule,
		})
	}
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.num_qubits
	}
	#[must_use]
	pub const fn num_bits(&self) -> usize {
		self.num_bits
	}
	/// # Errors
	/// Rejects an index outside this program's qubit range.
	pub const fn qubit(&self, index: usize) -> Result<QubitId> {
		if index >= self.num_qubits {
			Err(Error::InvalidId)
		} else {
			Ok(QubitId {
				owner: self.owner,
				index,
			})
		}
	}
	/// # Errors
	/// Rejects an index outside this program's classical bit range.
	pub const fn bit(&self, index: usize) -> Result<BitId> {
		if index >= self.num_bits {
			Err(Error::InvalidId)
		} else {
			Ok(BitId {
				owner: self.owner,
				index,
			})
		}
	}
	pub fn parameters(&self) -> impl ExactSizeIterator<Item = (ParameterId, &str)> {
		self.parameters.iter().enumerate().map(|(index, name)| {
			(
				ParameterId {
					owner: self.owner,
					index,
				},
				name.as_str(),
			)
		})
	}
	#[must_use]
	pub fn schedule(&self) -> &[OccurrenceId] {
		&self.schedule
	}
	/// Longest dependency path, counting each operation (including barriers
	/// and effects) as one layer. Sampling order alone adds no depth.
	#[must_use]
	pub fn dependency_depth(&self) -> usize {
		super::depth::schedule_depths(self.schedule.iter().filter_map(|&id| {
			let node = *self.nodes.get(&id)?;
			let incoming = self
				.graph
				.edges_directed(node, Direction::Incoming)
				.filter_map(|edge| Some((*self.graph.node_weight(edge.source())?, *edge.weight())));
			Some((id, false, incoming))
		}))
		.0
	}
	/// # Errors
	/// Rejects occurrence identifiers that do not belong to this program.
	pub fn has_dependency(&self, before: OccurrenceId, after: OccurrenceId) -> Result<bool> {
		let a = *self.nodes.get(&before).ok_or(Error::InvalidId)?;
		let b = *self.nodes.get(&after).ok_or(Error::InvalidId)?;
		if before == after {
			return Ok(false);
		}
		Ok(petgraph::algo::has_path_connecting(&self.graph, a, b, None))
	}
	/// # Errors
	/// Rejects effects and numerical operators without exact unitary semantics.
	pub fn into_unitary(self) -> Result<UnitaryCircuit> {
		if self.occurrences.iter().all(|o| o.operation.exact_unitary()) {
			Ok(UnitaryCircuit(self))
		} else {
			Err(Error::NotUnitary)
		}
	}
	pub(crate) fn bindings(&self, bindings: &[(ParameterId, f64)]) -> Result<Bindings> {
		Bindings::new(&self.provenance, self.limits, bindings)
	}
	/// # Errors
	/// Rejects missing, duplicate, foreign, or nonfinite bindings and nonfinite angle evaluation.
	pub fn bind(self, bindings: &[(ParameterId, f64)]) -> Result<BoundRegion> {
		let mut values = self.bindings(bindings)?;
		let by_id: BTreeMap<_, _> = self.occurrences.iter().map(|o| (o.id, o)).collect();
		let instructions = self
			.schedule
			.iter()
			.map(|id| {
				let o = by_id.get(id).ok_or(Error::InvalidId)?;
				let (operation, angle_targets) = o.operation.bind(&mut values)?;
				Ok(Instruction {
					id: *id,
					provenance: o.provenance,
					source: o.source.clone(),
					operation,
					angle_targets: angle_targets.into(),
				})
			})
			.collect::<Result<Vec<_>>>()?;
		let dependencies = self.dependencies();
		Ok(BoundRegion {
			// Binding clones each immutable matrix and oracle handle in place.
			storage: self.storage,
			num_qubits: self.num_qubits,
			num_bits: self.num_bits,
			source_snapshot_id: self.snapshot_id,
			snapshot_id: fresh_bound_snapshot_id()?,
			instructions,
			bindings: values.values,
			provenance: self.provenance,
			limits: self.limits,
			dependencies,
		})
	}
	#[must_use]
	pub const fn owner(&self) -> u64 {
		self.owner
	}
	#[must_use]
	pub const fn parameter_storage(&self) -> &Vec<String> {
		&self.parameters
	}
	/// The immutable graph inserts exactly one node per occurrence in
	/// vector order. An occurrence ID itself need not be a dense index.
	pub(crate) fn occurrence(&self, id: OccurrenceId) -> Option<&Occurrence> {
		self.occurrences
			.get(self.nodes.get(&id)?.index())
			.filter(|site| site.id == id)
	}

	#[must_use]
	pub const fn occurrences(&self) -> &Vec<Occurrence> {
		&self.occurrences
	}
	#[must_use]
	pub const fn explicit_edges(&self) -> &Vec<(OccurrenceId, OccurrenceId)> {
		&self.explicit_edges
	}
	#[must_use]
	pub const fn limits(&self) -> ProgramLimits {
		self.limits
	}
	#[must_use]
	pub const fn provenance_arc(&self) -> &Arc<ProvenanceGraph> {
		&self.provenance
	}
}

// Borrow only the inputs used by dependency construction. The checked
// coherent invocation shares the scheduler before the public enum switch.
pub(super) trait Access {
	fn qubits(&self) -> impl Iterator<Item = QubitId> + '_;
	fn visit_classical_bits(&self, visitor: &mut impl FnMut(BitId, BitAccess));
	fn stochastic(&self) -> bool;
}
impl Access for SemanticOperation {
	fn qubits(&self) -> impl Iterator<Item = QubitId> + '_ {
		self.qubits()
	}
	fn visit_classical_bits(&self, visitor: &mut impl FnMut(BitId, BitAccess)) {
		self.visit_classical_bits(visitor);
	}
	fn stochastic(&self) -> bool {
		self.stochastic()
	}
}

pub(super) struct Order {
	graph: DiGraph<OccurrenceId, DependencyKind, usize>,
	nodes: BTreeMap<OccurrenceId, NodeIndex<usize>>,
	pub(super) schedule: Vec<OccurrenceId>,
}

impl Order {
	#[expect(
		clippy::too_many_lines,
		reason = "Derive quantum, classical and sampling edges in one pass before Kahn scheduling"
	)]
	pub(super) fn new(
		occurrences: &[StoredOccurrence<impl Access>],
		explicit_edges: &[(OccurrenceId, OccurrenceId)],
		limits: ProgramLimits,
	) -> Result<Self> {
		let mut graph = DiGraph::<OccurrenceId, DependencyKind, usize>::default();
		let add_edge = |graph: &mut DiGraph<OccurrenceId, DependencyKind, usize>,
		                from: NodeIndex<usize>,
		                to: NodeIndex<usize>,
		                kind: DependencyKind|
		 -> Result<()> {
			if graph.edge_count() >= limits.max_dependencies {
				return Err(Error::Budget("dependency count"));
			}
			graph.add_edge(from, to, kind);
			Ok(())
		};
		let mut nodes = BTreeMap::new();
		let mut quantum = BTreeMap::new();
		let mut writes = BTreeMap::new();
		let mut readers: BTreeMap<BitId, Vec<NodeIndex<usize>>> = BTreeMap::new();
		let mut stochastic = None;
		for occurrence in occurrences {
			let node = graph.add_node(occurrence.id);
			nodes.insert(occurrence.id, node);
			for q in occurrence.operation.qubits() {
				if let Some(previous) = quantum.insert(q, node) {
					add_edge(&mut graph, previous, node, DependencyKind::Quantum)?;
				}
			}
			let mut classical_error = None;
			occurrence
				.operation
				.visit_classical_bits(&mut |bit, access| {
					if classical_error.is_some() {
						return;
					}
					let result = match access {
						crate::quantum::model::BitAccess::Write => {
							let mut res = if let Some(previous) = writes.insert(bit, node)
								&& previous != node
							{
								add_edge(&mut graph, previous, node, DependencyKind::Classical)
							} else {
								Ok(())
							};
							if res.is_ok() {
								for reader in readers.remove(&bit).unwrap_or_default() {
									if reader != node
										&& let Err(err) = add_edge(
											&mut graph,
											reader,
											node,
											DependencyKind::Classical,
										) {
										res = Err(err);
										break;
									}
								}
							}
							res
						}
						crate::quantum::model::BitAccess::Read => {
							let res = if let Some(previous) = writes.get(&bit)
								&& *previous != node
							{
								add_edge(&mut graph, *previous, node, DependencyKind::Classical)
							} else {
								Ok(())
							};
							if res.is_ok() {
								readers.entry(bit).or_default().push(node);
							}
							res
						}
					};
					if let Err(err) = result {
						classical_error = Some(err);
					}
				});
			if let Some(err) = classical_error {
				return Err(err);
			}
			if occurrence.operation.stochastic()
				&& let Some(previous) = stochastic.replace(node)
			{
				add_edge(&mut graph, previous, node, DependencyKind::Stochastic)?;
			}
		}
		for (a, b) in explicit_edges {
			let a = *nodes.get(a).ok_or(Error::InvalidId)?;
			let b = *nodes.get(b).ok_or(Error::InvalidId)?;
			add_edge(&mut graph, a, b, DependencyKind::Explicit)?;
		}
		// Kahn scheduling uses public occurrence order, never reusable graph slots.
		let mut degrees = BTreeMap::new();
		let mut ready = BinaryHeap::new();
		for node in graph.node_indices() {
			let degree = graph.edges_directed(node, Direction::Incoming).count();
			degrees.insert(node, degree);
			if degree == 0 {
				let &id = graph.node_weight(node).ok_or(Error::InvalidId)?;
				ready.push(Reverse((id, node)));
			}
		}
		let mut schedule = Vec::with_capacity(occurrences.len());
		while let Some(Reverse((id, node))) = ready.pop() {
			schedule.push(id);
			for edge in graph.edges_directed(node, Direction::Outgoing) {
				let target = edge.target();
				let degree = degrees.get_mut(&target).ok_or(Error::Cycle)?;
				*degree = degree.checked_sub(1).ok_or(Error::Cycle)?;
				if *degree == 0 {
					let &target_id = graph.node_weight(target).ok_or(Error::InvalidId)?;
					ready.push(Reverse((target_id, target)));
				}
			}
		}
		if schedule.len() != occurrences.len() {
			return Err(Error::Cycle);
		}

		Ok(Self {
			graph,
			nodes,
			schedule,
		})
	}
}
