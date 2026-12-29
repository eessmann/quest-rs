//! The schedule runs in forward order. A phase term consumes a site,
//! but has no instruction or matrix capture index.
use super::{FiniteHistory, OccurrenceId, Op, Result, RoutineBody, Site, SourceSpan};
use crate::{
	GateKind,
	quantum::{ProvenanceNode, provenance::storage as graph},
	semantic::{SemanticError as Error, retained::sum},
	ssa::{
		Routine,
		storage::{Budget, Output, Reader, Writer, bytes},
	},
};
use std::{collections::BTreeMap, sync::Arc};

impl FiniteHistory {
	pub(crate) fn certificates(&self) -> &[Arc<crate::quantum::evidence::CompilationEvidence>] {
		self.graph.evidence()
	}
}

fn invalid() -> Error {
	Error::invalid("invalid finite history")
}

#[derive(Default)]
pub struct Ordinals {
	histories: BTreeMap<*const FiniteHistory, usize>,
	graphs: graph::Ordinals,
	files: BTreeMap<*const u8, usize>,
}
impl Ordinals {
	pub(crate) fn write(
		&mut self,
		w: &mut Writer<'_, impl Output>,
		h: &Arc<FiniteHistory>,
		row: &Routine,
	) -> Result<()> {
		self.history(w, h)?;
		let RoutineBody::Coherent(body) = &row.body else {
			return Err(invalid());
		};
		w.list(&body.phase, |w, term| w.index(term.before_instruction))?;
		w.list(&body.instructions, |w, inst| match inst.operation {
			Op::Gate { gate, .. } => {
				w.tag(0)?;
				w.gate(gate)
			}
			Op::Fence => w.tag(1),
			Op::Matrix { capture, .. } => {
				w.tag(2)?;
				w.index(capture)
			}
			Op::Call(ref binding) => {
				w.tag(3)?;
				w.index(binding.routine.index())
			}
			Op::Conjugation { .. } | Op::Select { .. } => Err(invalid()),
		})
	}

	pub(in crate::routine) fn history(
		&mut self,
		w: &mut Writer<'_, impl Output>,
		h: &Arc<FiniteHistory>,
	) -> Result<()> {
		if graph::first(w, &mut self.histories, Arc::as_ptr(h))? {
			self.graphs.write(w, &h.graph)?;
			w.count(h.sites.len())?;
			for (position, site) in h.sites.iter().enumerate() {
				w.index(position)?;
				graph::occurrence(w, site.id)?;
				graph::root(w, site.provenance)?;
				w.optional(site.matrix_instruction, Writer::index)?;
				w.optional(site.source.as_ref(), |w, source| {
					if graph::first(w, &mut self.files, source.source().as_ptr())? && !w.comparing()
					{
						w.string(source.source())?;
					}
					w.index(source.range().start)?;
					w.index(source.range().end)
				})?;
			}
			w.list(&h.explicit, |w, &(a, b)| {
				graph::occurrence(w, a)?;
				graph::occurrence(w, b)
			})?;
		}
		Ok(())
	}
}

#[derive(Default)]
pub struct Pool {
	histories: Vec<Arc<FiniteHistory>>,
	graphs: graph::Pool,
	files: Vec<Arc<str>>,
}
impl Pool {
	pub(crate) fn retained(&self, budget: &mut Budget) -> Result<usize> {
		budget.work(self.histories.len())?;
		budget.work(self.files.len())?;
		let mut total = self.graphs.retained(budget)?;
		for h in &self.histories {
			total = sum([
				total,
				size_of::<[usize; 2]>(),
				size_of::<FiniteHistory>(),
				bytes::<Site>(h.sites.capacity())?,
				bytes::<(OccurrenceId, OccurrenceId)>(h.explicit.capacity())?,
			])?;
		}
		for file in &self.files {
			total = sum([total, size_of::<[usize; 2]>(), file.len()])?;
		}
		Ok(total)
	}

	pub(crate) fn read(&mut self, r: &mut Reader<'_>) -> Result<Record> {
		let history = if let Some(index) = graph::reference(r, &mut self.histories)? {
			Arc::clone(self.histories.get(index).ok_or_else(invalid)?)
		} else {
			let decoded = self.graphs.read(r)?;
			let mut positions = BTreeMap::new();
			let sites = r.list(42, |r| {
				let position = r.index()?;
				if position != positions.len() {
					return Err(invalid());
				}
				let id = decoded.occurrence(r)?;
				r.budget.tree_entry::<OccurrenceId, usize>(position)?;
				if positions.insert(id, position).is_some() {
					return Err(invalid());
				}
				let provenance = decoded.root(r)?;
				decoded.check(r, id, provenance)?;
				if let ProvenanceNode::Source(source) =
					decoded.graph.node(provenance).map_err(|_| invalid())?
					&& source != id
				{
					return Err(invalid());
				}
				let matrix_instruction = r.optional(Reader::index)?;
				let source = r.optional(|r| {
					let file = if let Some(index) = graph::reference(r, &mut self.files)? {
						Arc::clone(self.files.get(index).ok_or_else(invalid)?)
					} else {
						let name = r.string()?;
						let len = name.len();
						r.budget.reserve(size_of::<[usize; 2]>())?;
						r.budget.reserve(len)?;
						let file = Arc::<str>::from(name);
						r.budget.release(len);
						self.files.push(Arc::clone(&file));
						file
					};
					SourceSpan::new(file, r.index()?, r.index()?).map_err(|_| invalid())
				})?;
				Ok(Site {
					matrix_instruction,
					id,
					provenance,
					source,
				})
			})?;
			let explicit = r.list(32, |r| {
				let a = decoded.occurrence(r)?;
				let b = decoded.occurrence(r)?;
				if positions.get(&a).ok_or_else(invalid)?
					>= positions.get(&b).ok_or_else(invalid)?
				{
					return Err(Error::invalid("invalid finite dependency"));
				}
				Ok((a, b))
			})?;
			r.budget
				.reserve(const { size_of::<FiniteHistory>() + size_of::<[usize; 2]>() })?;
			let history = Arc::new(FiniteHistory {
				sites,
				explicit,
				graph: Arc::clone(&decoded.graph),
			});
			self.histories.push(Arc::clone(&history));
			history
		};
		let phases = r.indices()?;
		let instructions = r.list(1, |r| match r.tag()? {
			0 => Ok(Instruction::Gate(r.gate()?)),
			1 => Ok(Instruction::Fence),
			2 => Ok(Instruction::Matrix(r.index()?)),
			3 => Ok(Instruction::Call(r.index()?)),
			_ => Err(invalid()),
		})?;
		Ok(Record {
			history,
			phases,
			instructions,
		})
	}
}

enum Instruction {
	Gate(GateKind),
	Fence,
	Matrix(usize),
	Call(usize),
}

pub struct Record {
	history: Arc<FiniteHistory>,
	phases: Vec<usize>,
	instructions: Vec<Instruction>,
}
impl Record {
	pub(crate) fn scratch(&self) -> Result<usize> {
		sum([
			bytes::<Instruction>(self.instructions.capacity())?,
			bytes::<usize>(self.phases.capacity())?,
		])
	}

	pub(crate) fn bind(self, budget: &mut Budget, row: &Routine) -> Result<Arc<FiniteHistory>> {
		let RoutineBody::Coherent(body) = &row.body else {
			return Err(invalid());
		};
		let graph = &self.history.graph;
		let width = graph::width(graph);
		let angles = row
			.parameters
			.len()
			.checked_sub(width)
			.ok_or_else(invalid)?;
		if body.linear_arguments.len().checked_sub(1) != Some(width)
			|| (angles != 0 && angles != graph.parameter_count())
			|| self.phases.len() != body.phase.len()
			|| self.instructions.len() != body.instructions.len()
			|| self.phases.len().checked_add(self.instructions.len())
				!= Some(self.history.sites.len())
		{
			return Err(invalid());
		}
		budget.work(self.history.sites.len())?;
		// Each instruction may have several preceding phase terms. Match the
		// capture on the reverified definition, never the occurrence index.
		let mut sites = self.history.sites.iter();
		let mut phases = self.phases.into_iter().zip(&body.phase).peekable();
		for (index, (expected, actual)) in self
			.instructions
			.into_iter()
			.zip(&body.instructions)
			.enumerate()
		{
			while phases
				.next_if(|(position, term)| *position == index && term.before_instruction == index)
				.is_some()
			{
				if sites
					.next()
					.ok_or_else(invalid)?
					.matrix_instruction
					.is_some()
				{
					return Err(invalid());
				}
			}
			let matrix = match (expected, &actual.operation) {
				(Instruction::Gate(kind), Op::Gate { gate, .. }) if kind == *gate => None,
				(Instruction::Fence, Op::Fence) => None,
				(Instruction::Call(id), Op::Call(binding)) if id == binding.routine.index() => None,
				(Instruction::Matrix(key), Op::Matrix { capture, .. }) if key == *capture => {
					Some(index)
				}
				_ => return Err(invalid()),
			};
			if sites.next().ok_or_else(invalid)?.matrix_instruction != matrix {
				return Err(invalid());
			}
		}
		for ((position, term), site) in phases.zip(sites) {
			if position != body.instructions.len()
				|| term.before_instruction != position
				|| site.matrix_instruction.is_some()
			{
				return Err(invalid());
			}
		}
		Ok(self.history)
	}
}
