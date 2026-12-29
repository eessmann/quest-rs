//! Resolve imports while the candidate is still untrusted. Only the independent
//! verifier can turn the resulting table and actual bank into a publication.
mod admit;
mod cfg;
mod files;
pub use files::Files;
#[cfg(feature = "templates")]
pub use files::MacroLocation;
mod forward;
#[cfg(feature = "templates")]
pub(super) mod history;
mod prune;
#[cfg(feature = "templates")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "keep the stored authority crate-private even if the enclosing module is exported"
)]
pub(crate) mod storage;
use super::{Entry, FiniteHistory, Kind, Routine, check};
use crate::{
	Angle, ParameterId, QuantumPayload, SourceId, SourceSpan,
	classical::ScalarValue,
	semantic::{CompileLimits, SemanticError, retained::sum},
	ssa::{
		self, BlockId, Captures, CoherentOperation as Op, LinearId, ProgramId, RepeatCount,
		RoutineAngle, RoutineBinding, RoutineBody, RoutineId, RoutineKind, RoutineProgram, Slot,
		SlotId, SnapshotId, ValueId, VerifiedRoutineProgram,
		bindings::{Action, Site, Target},
	},
};
use forward::Forward;
use std::{
	collections::{BTreeMap, BTreeSet},
	sync::Arc,
};

type Result<T> = std::result::Result<T, SemanticError>;

/// The import declaration, distinct from an accidental reference past the end
/// of the caller's table. The capability is that of the supplied handle.
pub struct Import<'a> {
	local: RoutineId,
	entry: &'a Entry,
	kind: RoutineKind,
	angles_first: bool,
}

impl<'a> Import<'a> {
	pub const fn new<K: Kind>(local: RoutineId, handle: &'a Routine<K>) -> Self {
		Self {
			local,
			entry: &handle.entry,
			kind: K::KIND,
			angles_first: false,
		}
	}

	pub(crate) const fn local(&self) -> RoutineId {
		self.local
	}

	pub(crate) const fn kind(&self) -> RoutineKind {
		self.kind
	}

	/// Forwarding angle parameters creates new symbolic binding work, even
	/// for an otherwise unordered definition that ignores those angles.
	pub(crate) fn requires_order(&self) -> Result<bool> {
		let ordered = self
			.entry
			.owner
			.requires_order(self.entry.id)
			.ok_or_else(|| SemanticError::invalid("unknown imported definition"))?;
		Ok(ordered || (self.entry.angles != 0 && Forward::for_view(self)?.is_some()))
	}

	/// Typed select pairs positions within the two categories. Its SSA
	/// arms must also agree on the order of the parameter types.
	pub(crate) const fn angles_first(self) -> Self {
		Self {
			angles_first: true,
			..self
		}
	}
}

#[derive(Debug)]
pub struct Linked {
	verified: VerifiedRoutineProgram,
	lineage: Option<Arc<Lineage>>,
	#[cfg_attr(
		all(not(test), not(feature = "templates")),
		expect(dead_code, reason = "awaits structured source export")
	)]
	declarations: Vec<RoutineId>,
}

/// Only the handles extracted here inherit the original identity of an
/// unchanged import. A new external verification gets no such evidence.
#[derive(Clone, Debug, Default)]
pub struct Lineage {
	// CFG procedure views fold into calls. Keep their nontrivial counts
	// by original declaration position, even for an unused declaration.
	procedures: BTreeMap<usize, RepeatCount>,
	origins: BTreeMap<RoutineId, (SnapshotId, RoutineId)>,
	histories: BTreeMap<RoutineId, Arc<FiniteHistory>>,
	sources: BTreeMap<SourceId, (Option<SnapshotId>, SourceId)>,
	files: BTreeMap<SnapshotId, Arc<Files>>,
}

impl Lineage {
	/// Read-only finite source records retained alongside imported definitions.
	pub(crate) fn histories(&self) -> impl Iterator<Item = &Arc<FiniteHistory>> {
		self.histories.values()
	}

	pub fn source_storage(&self) -> impl Iterator<Item = &Arc<Files>> {
		self.files.values()
	}

	pub fn index_entries(&self) -> Result<usize> {
		sum([
			self.origins.len(),
			self.procedures.len(),
			self.histories.len(),
			self.sources.len(),
			self.files.len(),
		])
	}
}

impl Linked {
	#[cfg(feature = "templates")]
	pub(crate) fn retained_bytes(
		&self,
		storage: &mut crate::quantum::RetainedStorage,
		limits: CompileLimits,
		syntax: crate::semantic::template::SyntaxStorage,
		syntax_bytes: usize,
		files: &Arc<Files>,
	) -> Result<usize> {
		use crate::{diagnostic::ResourceKind, semantic::template::Invocation};
		let declarations = self
			.declarations
			.capacity()
			.checked_mul(size_of::<RoutineId>())
			.ok_or_else(|| SemanticError::budget("declaration storage"))?;
		let source = sum([
			size_of::<Invocation>(),
			size_of::<[usize; 2]>(),
			declarations,
		])?;
		storage
			.source(
				&self.verified,
				self.lineage.as_deref(),
				files,
				source,
				(syntax, syntax_bytes),
				limits,
			)
			.map_err(|error| {
				let (kind, limit) = match error {
					crate::quantum::Error::WorkLimit => (ResourceKind::CompileNodes, limits.nodes),
					_ => (ResourceKind::StorageBytes, limits.storage_bytes),
				};
				SemanticError::limit(kind, limit.saturating_add(1), limit, "linked source budget")
			})
	}

	#[cfg(feature = "templates")]
	pub(crate) fn storage_walk(&self) -> (usize, usize) {
		crate::quantum::RetainedStorage::source_walk(&self.verified, self.lineage.as_deref())
	}

	/// No external names to resolve or origins to rebase.
	pub(crate) const fn local(verified: VerifiedRoutineProgram) -> Self {
		Self {
			verified,
			lineage: None,
			declarations: Vec::new(),
		}
	}

	/// In declaration order, including unused imports and aliases.
	#[cfg_attr(
		all(not(test), not(feature = "templates")),
		expect(dead_code, reason = "awaits structured source export")
	)]
	pub(crate) fn declarations(&self) -> &[RoutineId] {
		&self.declarations
	}

	pub const fn verified(&self) -> &VerifiedRoutineProgram {
		&self.verified
	}
	pub fn routine<K: Kind>(&self, id: RoutineId) -> Result<Routine<K>> {
		let mut handle = Routine::<K>::from_verified(&self.verified, id)?;
		handle.entry.lineage.clone_from(&self.lineage);
		handle.entry.history = self
			.lineage
			.as_ref()
			.and_then(|l| l.histories.get(&id))
			.cloned();
		Ok(handle)
	}

	#[cfg_attr(
		all(not(test), not(feature = "templates")),
		expect(dead_code, reason = "awaits structured import")
	)]
	pub fn source_origin(&self, source: SourceId) -> Option<(Option<SnapshotId>, SourceId)> {
		if self.declarations.is_empty() {
			return Some((None, source));
		}
		self.lineage.as_ref()?.sources.get(&source).copied()
	}
}

#[derive(Clone, Copy)]
struct Source<'a> {
	program: &'a RoutineProgram,
	captures: &'a Captures,
	snapshot: Option<SnapshotId>,
	lineage: Option<&'a Lineage>,
}

impl<'a> Source<'a> {
	const fn template(program: &'a RoutineProgram, captures: &'a Captures) -> Self {
		Self {
			program,
			captures,
			snapshot: None,
			lineage: None,
		}
	}

	fn origin(self, id: RoutineId) -> Origin {
		if let Some(&(snapshot, original)) = self.lineage.and_then(|l| l.origins.get(&id)) {
			(Some(snapshot), original)
		} else {
			(self.snapshot, id)
		}
	}
}

type Origin = (Option<SnapshotId>, RoutineId);

#[derive(Default)]
struct Plan<'a> {
	sources: Vec<Source<'a>>,
	slots: Vec<(Source<'a>, &'a Slot<RoutineId>)>,
	rows: Vec<(Source<'a>, &'a ssa::Routine)>,
	ids: BTreeMap<Origin, usize>,
	blocks: Vec<(Source<'a>, &'a cfg::Block)>,
	procedures: BTreeMap<usize, RepeatCount>,
	forwards: Vec<(Forward<'a>, usize)>,
	histories: BTreeMap<usize, Arc<FiniteHistory>>,
}

impl<'a> Plan<'a> {
	fn include(&mut self, source: Source<'a>, id: RoutineId) -> Result<usize> {
		let row = source
			.program
			.routine(id)
			.ok_or_else(|| SemanticError::invalid("missing or foreign definition"))?;
		let key = source.origin(id);
		if let Some(index) = self.ids.get(&key) {
			return Ok(*index);
		}
		let index = self.rows.len();
		self.ids.insert(key, index);
		self.rows.push((source, row));
		Ok(index)
	}

	fn selected(&self, source: Source<'_>, id: RoutineId) -> bool {
		self.ids
			.get(&source.origin(id))
			.and_then(|&index| self.rows.get(index))
			.is_some_and(|(selected, row)| selected.snapshot == source.snapshot && row.id == id)
	}

	fn closure(
		&mut self,
		mut cursor: usize,
		admission: &mut admit::Admission,
		keep: impl Fn(BlockId) -> bool,
	) -> Result<()> {
		let mut by_routine = BTreeMap::<Origin, Vec<&cfg::Block>>::new();
		for source in &self.sources {
			for (index, block) in source.program.blocks.iter().enumerate() {
				if block.id != source.program.block_id(index)
					|| source.program.routine(block.region).is_none()
				{
					return Err(SemanticError::invalid("invalid block owner"));
				}
				if !keep(block.id) {
					continue;
				}
				by_routine
					.entry((source.snapshot, block.region))
					.or_default()
					.push(block);
			}
		}
		// An iterative queue of definitions, never of invocation paths.
		while let Some(&(source, row)) = self.rows.get(cursor) {
			if let RoutineBody::Coherent(body) = &row.body {
				admission.work(body.instructions.len())?;
				for binding in body
					.instructions
					.iter()
					.flat_map(|op| op.operation.bindings())
				{
					self.include(source, binding.routine)?;
				}
			}
			if let Some(blocks) = by_routine.get(&(source.snapshot, row.id)) {
				for block in blocks {
					admission.work(block.instructions.len())?;
					// A call with colliding formals has no linear operation,
					// yet its declaration belongs to this import's closure.
					if let Some(record) = source.checkpoints(block.id) {
						admission.work(record.path.len())?;
						for part in &record.path {
							admission.work(part.steps.len())?;
							for step in &part.steps {
								if let Action::Quantum {
									target: Target::Call(child),
									site: Site::Collision(_),
									..
								} = step.action
								{
									self.include(source, child)?;
								}
							}
						}
					}
				}
				for item in blocks.iter().flat_map(|block| &block.instructions) {
					if let ssa::InstructionKind::Call { region, .. } = item.kind {
						self.include(source, region)?;
					}
				}
			}
			cursor = cursor
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("link queue"))?;
		}
		for &source in &self.sources {
			for block in &source.program.blocks {
				if keep(block.id) && self.selected(source, block.region) {
					self.blocks.push((source, block));
				}
			}
			for (i, slot) in source.program.slots.iter().enumerate() {
				if slot.id != source.program.slot_id(i)
					|| source.program.routine(slot.region).is_none()
				{
					return Err(SemanticError::invalid("invalid slot owner"));
				}
				if self.selected(source, slot.region) {
					self.slots.push((source, slot));
				}
			}
		}

		Ok(())
	}

	fn collect(
		caller: &'a RoutineProgram,
		captures: &'a Captures,
		imports: &[Import<'a>],
		admission: &mut admit::Admission,
	) -> Result<Self> {
		let mut plan = Self::default();
		let template = Source::template(caller, captures);
		plan.sources.push(template);
		for (index, row) in caller.routines.iter().enumerate() {
			if row.id != caller.routine_id(index) {
				return Err(SemanticError::invalid("invalid template routine identity"));
			}
			plan.include(template, row.id)?;
		}
		// A plain handle extracted from the very same verified publication
		// shares its definitions with one carrying the import provenance.
		let lineage = imports
			.iter()
			.filter_map(|import| {
				let entry = import.entry;
				Some((entry.owner.snapshot(), entry.lineage.as_deref()?))
			})
			.collect::<BTreeMap<_, _>>();
		let mut seen = BTreeSet::new();
		for import in imports {
			let entry = import.entry;
			let snapshot = entry.owner.snapshot();
			let source = Source {
				program: entry.owner.program(),
				captures: entry.owner.captures(),
				snapshot: Some(snapshot),
				lineage: lineage.get(&snapshot).copied(),
			};
			if seen.insert(snapshot) {
				plan.sources.push(source);
			}
			let index = plan.include(source, entry.id)?;
			if let Some(history) = &entry.history {
				plan.histories.insert(index, Arc::clone(history));
			}
			if entry.repeat != RepeatCount::ONE
				&& source
					.program
					.routine(entry.id)
					.is_some_and(|r| matches!(r.body, RoutineBody::ControlFlow { .. }))
			{
				plan.procedures.insert(import.local.index(), entry.repeat);
			}
			if import.local.owner() != caller.id
				|| plan.ids.insert((None, import.local), index).is_some()
			{
				return Err(SemanticError::invalid("duplicate or foreign import"));
			}
		}
		plan.closure(caller.routines.len(), admission, |_| true)?;
		for import in imports {
			let alias = plan
				.ids
				.get_mut(&(None, import.local))
				.ok_or_else(|| SemanticError::invalid("missing import"))?;
			if let Some(wrapper) = Forward::for_view(import)? {
				let target = *alias;
				*alias = sum([plan.rows.len(), plan.forwards.len()])?;
				plan.forwards.push((wrapper, target));
			}
		}
		Ok(plan)
	}
}

#[derive(Default)]
struct Bank {
	scalars: Vec<ScalarValue>,
	exact: BTreeMap<usize, Angle>,
	indices: BTreeMap<(SnapshotId, usize), usize>,
	quantum: BTreeMap<usize, QuantumPayload>,
	payloads: BTreeMap<(SnapshotId, usize), usize>,
	next_payload: usize,
}

impl Bank {
	fn caller(captures: &Captures) -> Self {
		Self {
			quantum: (*captures.quantum).clone(),
			payloads: BTreeMap::new(),
			next_payload: 0,
			scalars: captures.scalars.to_vec(),
			exact: (*captures.exact).clone(),
			indices: BTreeMap::new(),
		}
	}

	fn quantum(&mut self, source: Source<'_>, key: usize) -> Result<usize> {
		let value = source
			.captures
			.quantum
			.get(&key)
			.ok_or_else(|| SemanticError::invalid("missing payload"))?;
		let Some(snapshot) = source.snapshot else {
			return Ok(key);
		};
		if let Some(index) = self.payloads.get(&(snapshot, key)) {
			return Ok(*index);
		}
		while self.quantum.contains_key(&self.next_payload) {
			self.next_payload = self
				.next_payload
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("payload index"))?;
		}
		self.payloads.insert((snapshot, key), self.next_payload);
		self.quantum.insert(self.next_payload, value.clone());
		Ok(self.next_payload)
	}

	fn scalar(&mut self, source: Source<'_>, key: usize) -> Result<usize> {
		let bank = source.captures;
		let value = bank
			.scalars
			.get(key)
			.ok_or_else(|| SemanticError::invalid("missing scalar capture"))?;
		let Some(snapshot) = source.snapshot else {
			return Ok(key);
		};
		Ok(*self.indices.entry((snapshot, key)).or_insert_with(|| {
			let index = self.scalars.len();
			self.scalars.push(*value);
			if let Some(angle) = bank.exact.get(&key) {
				self.exact.insert(index, angle.clone());
			}
			index
		}))
	}
}

struct Rebase<'a> {
	bank: Bank,
	values: BTreeMap<(Option<SnapshotId>, ValueId), ValueId>,
	blocks: BTreeMap<(Option<SnapshotId>, BlockId), BlockId>,
	sources: BTreeMap<(Option<SnapshotId>, SourceId), SourceId>,
	next_source: u64,
	plan: &'a Plan<'a>,
	dest: ProgramId,
	angle_owner: u64,
	slots: BTreeMap<(Option<SnapshotId>, SlotId), SlotId>,
	linear: BTreeMap<(Option<SnapshotId>, LinearId), LinearId>,
}

impl Rebase<'_> {
	fn namespaces(&mut self, program: &mut RoutineProgram) -> Result<()> {
		for &(source, input) in &self.plan.slots {
			let mut slot = input.clone();
			slot.region = self.routine(source, input.region)?;
			slot.id = program.slot_id(program.slots.len());
			self.slots.insert((source.snapshot, input.id), slot.id);
			program.slots.push(slot);
		}
		for (index, &(source, block)) in self.plan.blocks.iter().enumerate() {
			self.blocks
				.insert((source.snapshot, block.id), program.block_id(index));
			for value in block
				.arguments
				.iter()
				.chain(block.instructions.iter().flat_map(|op| &op.results))
			{
				if value.id.owner() != source.program.id {
					return Err(SemanticError::invalid("foreign SSA definition"));
				}
				self.values.insert((source.snapshot, value.id), value.id);
			}
		}
		// Snapshots identify sources, but only declaration order determines
		// their positions. Keep sparse IDs in order within each source for
		// constant propagation, visiting each definition once.
		let mut index = 0;
		for source in &self.plan.sources {
			let key = |i| (source.snapshot, ValueId::new(source.program.id, i));
			for (_, id) in self.values.range_mut(key(0)..=key(usize::MAX)) {
				*id = ValueId::new(program.id, index);
				index = sum([index, 1])?;
			}
		}

		Ok(())
	}

	fn span(&mut self, source: Source<'_>, span: Option<SourceSpan>) -> Result<Option<SourceSpan>> {
		let Some(span) = span else {
			return Ok(None);
		};

		if source.snapshot.is_none() {
			return Ok(Some(span));
		}
		let origin = source
			.lineage
			.and_then(|l| l.sources.get(&span.source()))
			.map_or_else(
				|| (source.snapshot, span.source()),
				|&(snapshot, id)| (snapshot.or(source.snapshot), id),
			);
		let id = if let Some(&id) = self.sources.get(&origin) {
			id
		} else {
			while self
				.sources
				.contains_key(&(None, SourceId::new(self.next_source)))
			{
				self.next_source = self
					.next_source
					.checked_add(1)
					.ok_or_else(|| SemanticError::budget("source identity"))?;
			}
			let id = SourceId::new(self.next_source);
			self.next_source = self
				.next_source
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("source identity"))?;
			self.sources.insert(origin, id);
			id
		};
		SourceSpan::location(id, span.range())
			.map(Some)
			.map_err(|_| SemanticError::invalid("invalid span"))
	}

	fn routine(&self, source: Source<'_>, id: RoutineId) -> Result<RoutineId> {
		let index = self
			.plan
			.ids
			.get(&source.origin(id))
			.ok_or_else(|| SemanticError::invalid("unknown or foreign routine reference"))?;
		Ok(RoutineId::new(self.dest, *index))
	}

	fn linear(&mut self, source: Source<'_>, id: LinearId) -> Result<LinearId> {
		if id.owner() != source.program.id {
			return Err(SemanticError::invalid("foreign linear value"));
		}
		let next = LinearId::new(self.dest, self.linear.len());
		Ok(*self.linear.entry((source.snapshot, id)).or_insert(next))
	}

	fn slot(&self, source: Source<'_>, id: SlotId) -> Result<SlotId> {
		self.slots
			.get(&(source.snapshot, id))
			.copied()
			.ok_or_else(|| SemanticError::invalid("foreign or missing slot"))
	}

	fn angle(&self, source: Source<'_>, angle: &mut RoutineAngle) -> Result<()> {
		if let RoutineAngle::Value(id) = angle {
			*id = self.value(source, *id)?;
		}
		if let RoutineAngle::Expression(expr) = angle {
			let mut names = BTreeMap::new();
			for param in expr
				.parameters()
				.map_err(|_| SemanticError::invalid("invalid routine angle"))?
			{
				if param.owner() != source.program.angle_owner {
					return Err(SemanticError::invalid("foreign routine angle"));
				}
				let slot = self.slot(source, source.program.slot_id(param.index()))?;
				let id = ParameterId {
					owner: self.angle_owner,
					index: slot.index(),
				};
				names.insert(
					param,
					Angle::parameter(id).map_err(|_| SemanticError::budget("routine angle"))?,
				);
			}
			*expr = expr
				.substitute(&names, self.angle_owner)
				.map_err(|_| SemanticError::budget("routine angle substitution"))?;
		}
		Ok(())
	}

	fn binding(&self, source: Source<'_>, binding: &mut RoutineBinding) -> Result<()> {
		binding.routine = self.routine(source, binding.routine)?;
		for angle in &mut binding.angles {
			self.angle(source, angle)?;
		}
		Ok(())
	}

	fn definition(&mut self, source: Source<'_>, row: &ssa::Routine) -> Result<ssa::Routine> {
		let mut result = row.clone();
		result.id = self.routine(source, row.id)?;
		for param in &mut result.parameters {
			*param = self.slot(source, *param)?;
		}
		let body = match &mut result.body {
			RoutineBody::ControlFlow { entry } => {
				*entry = self.block_id(source, *entry)?;
				return Ok(result);
			}
			RoutineBody::Coherent(body) => body,
		};
		body.bindings = body
			.bindings
			.map(|id| self.block_id(source, id))
			.transpose()?;
		for term in &mut body.phase {
			term.span = self.span(source, term.span)?;
			self.angle(source, &mut term.angle)
				.map_err(|e| e.at(term.span))?;
		}
		for value in &mut body.linear_arguments {
			value.id = self.linear(source, value.id)?;
		}
		for item in &mut body.instructions {
			item.span = self.span(source, item.span)?;
			for id in &mut item.linear_operands {
				*id = self.linear(source, *id).map_err(|e| e.at(item.span))?;
			}
			for value in &mut item.linear_results {
				value.id = self.linear(source, value.id).map_err(|e| e.at(item.span))?;
			}
			match &mut item.operation {
				Op::Call(binding) => self.binding(source, binding),
				Op::Conjugation { outside, middle }
				| Op::Select {
					zero: outside,
					one: middle,
					..
				} => self
					.binding(source, outside)
					.and_then(|()| self.binding(source, middle)),
				Op::Gate { angles, .. } => angles
					.iter_mut()
					.try_for_each(|angle| self.angle(source, angle)),
				Op::Matrix { capture, .. } => self
					.bank
					.quantum(source, *capture)
					.map(|index| *capture = index),
				Op::Fence => Ok(()),
			}
			.map_err(|e| e.at(item.span))?;
		}
		for id in &mut body.linear_outputs {
			*id = self.linear(source, *id)?;
		}
		Ok(result)
	}
}

type Sources = BTreeMap<(Option<SnapshotId>, SourceId), SourceId>;

// Failed links carry a template span without a linked source map. Never
// rename the caller's locations or allow an import to claim one.
fn caller_sources(caller: &RoutineProgram, mut ids: Sources) -> Sources {
	let mut record = |span: Option<SourceSpan>| {
		if let Some(span) = span {
			ids.insert((None, span.source()), span.source());
		}
	};
	for row in &caller.routines {
		if let RoutineBody::Coherent(body) = &row.body {
			for phase in &body.phase {
				record(phase.span);
			}
			for item in &body.instructions {
				record(item.span);
			}
		}
	}
	for step in caller
		.source
		.iter()
		.flatten()
		.flat_map(|record| &record.path)
		.flat_map(|part| &part.steps)
	{
		record(step.span);
	}
	for item in caller.blocks.iter().flat_map(|b| &b.instructions) {
		record(item.span);
	}
	ids
}

fn reserve_sources(
	sources: impl Iterator<Item = SourceId>,
	admission: &mut admit::Admission,
) -> Result<Sources> {
	let mut ids = Sources::new();
	for id in sources {
		admission.work(1)?;
		if let std::collections::btree_map::Entry::Vacant(entry) = ids.entry((None, id)) {
			admission.index(1)?;
			entry.insert(id);
		}
	}
	Ok(ids)
}

/// Resolve only explicitly declared imports. All local rows are retained,
/// including unreachable definitions. Imported closures include every static
/// edge, even at zero repetitions. Inputs stay available after failure.
pub fn link(
	caller: &RoutineProgram,
	captures: &Captures,
	imports: &[Import<'_>],
	limits: CompileLimits,
) -> Result<Linked> {
	with_sources(caller, captures, imports, std::iter::empty(), limits)
}

/// Reserve source identities even if a source has no emitted instruction.
pub fn with_sources(
	caller: &RoutineProgram,
	captures: &Captures,
	imports: &[Import<'_>],
	sources: impl Iterator<Item = SourceId>,
	limits: CompileLimits,
) -> Result<Linked> {
	let mut admission = admit::Admission::inputs(caller, captures, imports, limits)?;
	if captures
		.exact
		.keys()
		.any(|&key| key >= captures.scalars.len())
	{
		return Err(SemanticError::invalid(
			"missing scalar capture for exact angle",
		));
	}
	let plan = Plan::collect(caller, captures, imports, &mut admission)?;
	let ids = reserve_sources(sources, &mut admission)?;
	admission.copies(&plan, Some(caller))?;
	let (program, rebase, mut lineage) = rebuild(
		&plan,
		Bank::caller(captures),
		caller_sources(caller, ids),
		None,
		limits,
	)?;
	let source = Source::template(caller, captures);
	let declarations = imports
		.iter()
		.map(|i| rebase.routine(source, i.local))
		.collect::<Result<Vec<_>>>()?;
	lineage.retain_imported_files(&plan, &rebase.sources);
	lineage.sources = rebase
		.sources
		.into_iter()
		.map(|(origin, id)| (id, origin))
		.collect();
	let captures = Captures {
		scalars: rebase.bank.scalars.into(),
		exact: rebase.bank.exact.into(),
		quantum: rebase.bank.quantum.into(),
	};
	lineage.procedures = plan.procedures;
	let limits = admission.verification(&captures)?;
	Ok(Linked {
		verified: program.verify_with_captures(captures, limits)?,
		lineage: Some(Arc::new(lineage)),
		declarations,
	})
}

// Both import resolution and pruning use the same definition and use
// renaming pass. Callers admit the plan before allocating these tables.
fn rebuild<'a>(
	plan: &'a Plan<'a>,
	bank: Bank,
	sources: Sources,
	selection: Option<&prune::Selection>,
	limits: CompileLimits,
) -> Result<(RoutineProgram, Rebase<'a>, Lineage)> {
	let template = *plan
		.sources
		.first()
		.ok_or_else(|| SemanticError::invalid("missing template"))?;
	let caller = template.program;
	let slots = plan
		.forwards
		.iter()
		.try_fold(plan.slots.len(), |count, (view, _)| {
			sum([count, view.slots()?])
		})?;
	let mut program = RoutineProgram::with_capacity(
		sum([plan.rows.len(), plan.forwards.len()])?,
		plan.blocks.len(),
		slots,
		limits,
	)?;
	let mut rebase = Rebase {
		plan,
		bank,
		values: BTreeMap::new(),
		blocks: BTreeMap::new(),
		sources,
		next_source: 0,
		dest: program.id,
		angle_owner: program.angle_owner,
		slots: BTreeMap::new(),
		linear: BTreeMap::new(),
	};
	if caller.routine(caller.entry).is_none() {
		return Err(SemanticError::invalid("missing template entry"));
	}
	rebase.namespaces(&mut program)?;
	let mapped = plan
		.blocks
		.iter()
		.any(|(source, _)| !source.program.source.is_empty());
	if mapped {
		program.source = Vec::with_capacity(plan.blocks.len());
	}
	for &(source, block) in &plan.blocks {
		if mapped {
			program.source.push(rebase.checkpoints(source, block.id)?);
		}
		program.blocks.push(rebase.block(source, block, selection)?);
	}
	program.entry = rebase.routine(template, caller.entry)?;
	let mut lineage = Lineage::default();
	for &(source, row) in &plan.rows {
		let definition = rebase.definition(source, row)?;
		if let (Some(snapshot), origin) = source.origin(row.id) {
			lineage.origins.insert(definition.id, (snapshot, origin));
		}
		if let Some(history) = source
			.lineage
			.and_then(|l| l.histories.get(&row.id))
			.or_else(|| plan.histories.get(&definition.id.index()))
		{
			lineage.histories.insert(definition.id, Arc::clone(history));
		}
		program.routines.push(definition);
	}
	if !plan.forwards.is_empty() {
		let mut values = program.value_allocator(limits)?;
		for (view, target) in &plan.forwards {
			view.append(*target, &mut program, &mut values)?;
		}
	}
	Ok((program, rebase, lineage))
}
