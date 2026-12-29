//! Fresh, history-only namespaces for the stored graph and its site references.
//! No stored owner, node or snapshot can resolve a live operation.
mod certificate;
mod proof;
mod validation;
use super::{NodeKind, OccurrenceId, ProvenanceGraph, ProvenanceId};
use crate::{
	quantum::{evidence::CompilationEvidence, fresh_program_owner},
	semantic::{SemanticError as Error, retained::sum},
	ssa::storage::{Budget, Identity, Output, Reader, Writer, bytes},
};
use std::{collections::BTreeMap, sync::Arc};

type Result<T> = std::result::Result<T, Error>;

fn invalid() -> Error {
	Error::invalid("invalid stored provenance")
}

/// Addresses are pinned by the borrowed publication during this write.
/// The stream contains only the first-use ordinal.
pub fn first<K: Ord>(
	w: &mut Writer<'_, impl Output>,
	map: &mut BTreeMap<K, usize>,
	key: K,
) -> Result<bool> {
	let (index, fresh) = w.budget.ordinal(map, key)?;
	w.index(index)?;
	Ok(fresh)
}

pub fn reference<T>(r: &mut Reader<'_>, table: &mut Vec<T>) -> Result<Option<usize>> {
	let index = r.index()?;
	if index < table.len() {
		return Ok(Some(index));
	}
	if index != table.len() {
		return Err(invalid());
	}
	r.budget.grow(table, 1)?;
	Ok(None)
}

pub fn occurrence(w: &mut Writer<'_, impl Output>, id: OccurrenceId) -> Result<()> {
	w.identity(Identity::Owner(id.owner()))?;
	w.index(id.index())
}
pub fn root(w: &mut Writer<'_, impl Output>, id: ProvenanceId) -> Result<()> {
	w.index(id.index())?;
	w.identity(Identity::Node(id.identity()))
}

#[derive(Default)]
pub struct Ordinals {
	graphs: BTreeMap<*const ProvenanceGraph, usize>,
	certificates: BTreeMap<*const CompilationEvidence, usize>,
}
impl Ordinals {
	pub(crate) fn write(
		&mut self,
		w: &mut Writer<'_, impl Output>,
		graph: &Arc<ProvenanceGraph>,
	) -> Result<()> {
		if !first(w, &mut self.graphs, Arc::as_ptr(graph))? {
			return Ok(());
		}
		w.identity(Identity::Owner(graph.owner))?;
		w.index(graph.num_qubits)?;
		w.index(graph.num_bits)?;
		w.index(graph.parameter_count)?;
		w.index(graph.source_count)?;
		w.index(graph.next_occurrence)?;
		w.count(graph.inputs.len())?;
		w.list(&graph.nodes, |w, node| {
			w.identity(Identity::Node(node.identity))?;
			match &node.kind {
				NodeKind::Source(id) => {
					w.tag(0)?;
					occurrence(w, *id)
				}
				NodeKind::Rewrite(range) => {
					w.tag(1)?;
					w.list(
						graph.inputs.get(range.clone()).ok_or_else(invalid)?,
						|w, id| root(w, *id),
					)
				}
			}
		})?;
		w.list(&graph.evidence, |w, record| {
			if first(w, &mut self.certificates, Arc::as_ptr(record))? {
				certificate::write(w, record)?;
			}
			Ok(())
		})
	}
}

/// The old identities are consulted only while resolving the local stream.
pub struct Decoded {
	owner: u64,
	identities: Vec<u64>,
	pub(crate) graph: Arc<ProvenanceGraph>,
	rewrites: validation::Rewrites,
}
impl Decoded {
	pub(crate) fn check(
		&self,
		r: &mut Reader<'_>,
		id: OccurrenceId,
		root: ProvenanceId,
	) -> Result<()> {
		self.rewrites
			.check(&mut r.budget, &self.graph, id.index(), root)
	}
	pub(crate) fn occurrence(&self, r: &mut Reader<'_>) -> Result<OccurrenceId> {
		let owner = r.word()?;
		let index = r.index()?;
		if owner != self.owner || index >= self.graph.next_occurrence {
			return Err(invalid());
		}
		Ok(OccurrenceId {
			owner: self.graph.owner,
			index,
		})
	}
	pub(crate) fn root(&self, r: &mut Reader<'_>) -> Result<ProvenanceId> {
		lookup(r, &self.identities, &self.graph.nodes)
	}
}
pub const fn width(graph: &ProvenanceGraph) -> usize {
	graph.num_qubits
}

fn lookup(r: &mut Reader<'_>, identities: &[u64], nodes: &[super::Node]) -> Result<ProvenanceId> {
	let index = r.index()?;
	let recorded = r.word()?;
	if identities.get(index) != Some(&recorded) {
		return Err(invalid());
	}
	let node = nodes.get(index).ok_or_else(invalid)?;
	Ok(ProvenanceId {
		index,
		identity: node.identity,
	})
}

#[derive(Default)]
pub struct Pool {
	graphs: Vec<Decoded>,
	nodes: BTreeMap<u64, (usize, usize)>,
	certificates: Vec<Arc<CompilationEvidence>>,
}
impl Pool {
	// Lookup maps, historical IDs and traversal scratch expire before
	// verification. Count each graph and each shared proof allocation once.
	pub(crate) fn retained(&self, budget: &mut Budget) -> Result<usize> {
		budget.work(self.graphs.len())?;
		budget.work(self.certificates.len())?;
		let mut total = 0;
		for decoded in &self.graphs {
			let graph = &decoded.graph;
			let without_records = graph
				.retained_bytes()
				.map_err(|_| Error::budget("finite graph storage"))?
				.checked_sub(graph.record_bytes)
				.ok_or_else(invalid)?;
			total = sum([total, size_of::<[usize; 2]>(), without_records])?;
		}
		for record in &self.certificates {
			budget.work(record.candidate.operations.len())?;
			total = sum([total, size_of::<[usize; 2]>(), record.retained_bytes()])?;
		}
		Ok(total)
	}

	// Independent edits copy a prefix and keep the same Arc certificates.
	// Reuse fresh identities only after matching the entire prefix, including
	// each parent list. A number alone cannot identify a shared node.
	fn append(
		&mut self,
		r: &mut Reader<'_>,
		owner: u64,
		identity: u64,
		graph: &mut ProvenanceGraph,
		kind: NodeKind,
	) -> Result<()> {
		let index = graph.nodes.len();
		if let Some(&(prior, at)) = self.nodes.get(&identity) {
			let history = self.graphs.get(prior).ok_or_else(invalid)?;
			let old = &history.graph;
			if index != at
				|| owner != history.owner
				|| old.num_bits != graph.num_bits
				|| old.num_qubits != graph.num_qubits
				|| old.parameter_count != graph.parameter_count
				|| old.source_count != graph.source_count
				|| graph.nodes.last().map(|n| n.identity)
					!= index
						.checked_sub(1)
						.and_then(|i| old.nodes.get(i))
						.map(|n| n.identity)
			{
				return Err(invalid());
			}
			let node = old.nodes.get(index).ok_or_else(invalid)?;
			match (&node.kind, kind) {
				(NodeKind::Source(a), NodeKind::Source(b)) if a.index() == b.index() => (),
				(NodeKind::Rewrite(a), NodeKind::Rewrite(b))
					if a == &b && old.inputs.get(a.clone()) == graph.inputs.get(b.clone()) => {}
				_ => return Err(invalid()),
			}
			graph.owner = old.owner;
			graph.nodes.push(node.clone());
		} else {
			r.budget
				.tree_entry::<u64, (usize, usize)>(self.nodes.len())?;
			self.nodes.insert(identity, (self.graphs.len(), index));
			graph
				.append(kind)
				.map_err(|_| Error::budget("provenance identities"))?;
		}
		Ok(())
	}

	pub(crate) fn read(&mut self, r: &mut Reader<'_>) -> Result<&Decoded> {
		if let Some(index) = reference(r, &mut self.graphs)? {
			return self.graphs.get(index).ok_or_else(invalid);
		}
		let owner = r.word()?;
		let fresh = fresh_program_owner().map_err(|_| Error::budget("finite owners"))?;
		let mut graph = ProvenanceGraph::new(fresh, r.index()?, r.index()?);
		graph.parameter_count = r.index()?;
		graph.source_count = r.index()?;
		graph.next_occurrence = r.index()?;
		if !(1..u64::MAX).contains(&owner)
			|| graph.num_qubits == 0
			|| graph.next_occurrence < graph.source_count
		{
			return Err(invalid());
		}
		r.budget
			.reserve(const { size_of::<ProvenanceGraph>() + size_of::<[usize; 2]>() })?;
		let edges = r.count(16)?;
		let count = r.count(17)?;
		if count < graph.source_count {
			return Err(invalid());
		}
		r.budget.reserve(bytes::<ProvenanceId>(edges)?)?;
		graph
			.inputs
			.try_reserve_exact(edges)
			.map_err(|_| Error::budget("finite edges"))?;
		r.budget.reserve(bytes::<super::Node>(count)?)?;
		r.budget.reserve(bytes::<u64>(count)?)?;
		let mut identities = Vec::new();
		graph
			.nodes
			.try_reserve_exact(count)
			.map_err(|_| Error::budget("finite nodes"))?;
		identities
			.try_reserve_exact(count)
			.map_err(|_| Error::budget("finite identities"))?;
		for index in 0..count {
			let identity = r.word()?;
			if identity == u64::MAX || identity <= identities.last().copied().unwrap_or(0) {
				return Err(invalid());
			}
			let kind = match r.tag()? {
				0 if index < graph.source_count && r.word()? == owner && r.index()? == index => {
					NodeKind::Source(OccurrenceId {
						owner: graph.owner,
						index,
					})
				}
				1 if index >= graph.source_count => {
					let start = graph.inputs.len();
					let end = start
						.checked_add(r.index()?)
						.filter(|&end| end <= edges)
						.ok_or_else(invalid)?;
					for _ in start..end {
						graph.inputs.push(lookup(r, &identities, &graph.nodes)?);
					}
					NodeKind::Rewrite(start..end)
				}
				_ => return Err(invalid()),
			};
			self.append(r, owner, identity, &mut graph, kind)?;
			identities.push(identity);
		}
		if graph.inputs.len() != edges {
			return Err(invalid());
		}
		let mut decoded = Decoded {
			owner,
			identities,
			graph: Arc::new(graph),
			rewrites: validation::Rewrites::default(),
		};
		let evidence = r.list(8, |r| {
			if let Some(index) = reference(r, &mut self.certificates)? {
				return Ok(Arc::clone(
					self.certificates.get(index).ok_or_else(invalid)?,
				));
			}
			r.budget
				.reserve(const { size_of::<CompilationEvidence>() + size_of::<[usize; 2]>() })?;
			let record = Arc::new(decoded.certificate(r)?);
			self.certificates.push(Arc::clone(&record));
			Ok(record)
		})?;
		let graph = Arc::get_mut(&mut decoded.graph).ok_or_else(invalid)?;
		for record in &evidence {
			r.budget.work(record.candidate.operations.len())?;
			graph.record_bytes = sum([graph.record_bytes, record.retained_bytes()])?;
		}
		graph.evidence = evidence;
		decoded.rewrites = validation::Rewrites::read(&mut r.budget, graph)?;
		self.graphs.push(decoded);
		self.graphs.last().ok_or_else(invalid)
	}
}
