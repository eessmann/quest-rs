//! Check declarations on the source draft before any imports are linked.
mod resolve;
#[cfg(feature = "templates")]
#[cfg_attr(
	not(test),
	expect(dead_code, reason = "used by stored caller admission")
)]
pub(super) mod stored;
#[cfg(test)]
mod tests;

use crate::{
	Routine, SourceId, SourceSpan, Unitary,
	classical::{FloatWidth, ScalarType},
	quantum::RetainedStorage,
	routine::Callee,
	semantic::{
		CompileLimits, ErrorKind, SemanticError, compile, draft,
		module::admit_syntax,
		retained::{Heap as _, sum},
	},
	ssa::{Captures, RegionId},
	syntax,
};

use std::sync::Arc;

/// The constraint emitted at the Rust capture expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requirement {
	Unitary,
	Coherent,
}

/// The constructor records the Rust constraint used before erasure. A
/// caller cannot present a weakened handle as a unitary obligation.
pub struct Argument {
	position: usize,
	requirement: Requirement,
	callee: Callee,
}

impl Argument {
	#[must_use]
	pub const fn unitary(position: usize, handle: Routine<Unitary>) -> Self {
		Self {
			position,
			requirement: Requirement::Unitary,
			callee: Callee::Unitary(handle),
		}
	}

	/// Require a coherent handle before erasing its Rust type.
	#[must_use]
	pub fn routine<K: crate::routine::Coherent>(position: usize, handle: Routine<K>) -> Self {
		Self::coherent(position, Callee::from(handle))
	}

	pub(super) const fn coherent(position: usize, callee: Callee) -> Self {
		Self {
			position,
			requirement: Requirement::Coherent,
			callee,
		}
	}
}

pub struct Unresolved {
	#[cfg(feature = "templates")]
	pub(super) retained_bytes: usize,
	#[cfg(feature = "templates")]
	pub(super) syntax_bytes: usize,
	pub(super) syntax: Arc<syntax::Module>,
	source: compile::CheckedDraft,
	imports: Vec<compile::Import>,
	pub(super) scalars: Arc<Vec<ScalarSite>>,
	limits: CompileLimits,
}

impl Unresolved {
	pub(crate) fn admit(
		syntax: syntax::Module,
		mut limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		#[cfg(feature = "templates")]
		let available = limits.storage_bytes;
		let (syntax_bytes, _) = admit_syntax(&syntax, limits)?;
		if let Some(declaration) = syntax
			.statements
			.iter()
			.find(|item| matches!(item.kind, syntax::StatementKind::Oracle { .. }))
		{
			return Err(SemanticError::new(
				ErrorKind::Capability,
				"`oracle` declarations were removed. Use `routine name[width] = ${handle};` with a unitary or numerical routine",
			)
			.at(declaration.span));
		}
		reserve(&mut limits, syntax_bytes)?;
		let (mut source, imports) = compile::source(&syntax, limits)?;
		if let Some(item) = imports
			.iter()
			.find(|item| matches!(item.interface, compile::ImportInterface::Procedure))
		{
			return Err(SemanticError::new(
				ErrorKind::Capability,
				"procedure imports require a structured builder",
			)
			.at(item.span));
		}
		reserve(&mut limits, decision_bytes(&source, &imports)?)?;
		let scalars = compact(&mut source.program, &imports, limits)?;
		reserve(&mut limits, size_of_val(scalars.as_slice()))?;
		let source = source.promote(limits)?;
		reserve(&mut limits, source.program.heap()?)?;
		Ok(Self {
			#[cfg(feature = "templates")]
			retained_bytes: available.saturating_sub(limits.storage_bytes),
			#[cfg(feature = "templates")]
			syntax_bytes,
			syntax: Arc::new(syntax),
			source,
			imports,
			scalars: Arc::new(scalars),
			limits,
		})
	}

	#[must_use]
	pub fn syntax(&self) -> &syntax::Module {
		&self.syntax
	}

	/// The original expression position and span for a compact scalar index.
	#[must_use]
	pub fn scalar_site(&self, index: usize) -> Option<(usize, Option<SourceSpan>)> {
		self.scalars
			.get(index)
			.map(|site| (site.position, site.span))
	}

	/// The original operation that requires this unitary handle.
	#[must_use]
	pub fn exact_span(&self, position: usize) -> Option<crate::SourceSpan> {
		self.source.gates.exact_captures.get(&position)?.span()
	}

	pub fn requirements(&self) -> impl ExactSizeIterator<Item = (usize, Requirement)> {
		self.imports.iter().map(|import| {
			let obligation = if self
				.source
				.gates
				.exact_captures
				.contains_key(&import.capture)
			{
				Requirement::Unitary
			} else {
				Requirement::Coherent
			};
			(import.capture, obligation)
		})
	}

	pub(super) fn bind<'a>(
		&'a self,
		captures: &'a Captures,
		handles: &'a [Argument],
	) -> Result<Binding<'a>, SemanticError> {
		let mut remaining = self.limits;
		reserve(
			&mut remaining,
			sum([
				size_of_val(handles),
				size_of_val(captures),
				size_of::<RetainedStorage>(),
			])?,
		)?;
		let mut storage = RetainedStorage::default();
		for (declaration, actual) in self.imports.iter().zip(handles) {
			if actual.position != declaration.capture {
				return Err(
					SemanticError::invalid("wrong routine capture position").at(declaration.span)
				);
			}
			match (
				self.source.gates.exact_captures.get(&declaration.capture),
				actual.requirement,
			) {
				(Some(required), Requirement::Coherent) => {
					return Err(required.error_for("routine").at(declaration.span));
				}
				(None, Requirement::Unitary) => {
					return Err(SemanticError::invalid("unexpected unitary obligation")
						.at(declaration.span));
				}
				_ => {}
			}
			declaration.check(&actual.callee)?;
			remaining = actual
				.callee
				.reserve(&mut storage, remaining)
				.map_err(|e| e.at(declaration.span))?;
		}
		if handles.len() != self.imports.len() {
			return Err(
				SemanticError::invalid("wrong number of routine captures").at(self
					.imports
					.get(handles.len())
					.and_then(|import| import.span)),
			);
		}
		let scalar_span = |index: usize| self.scalars.get(index).and_then(|site| site.span);
		if self.scalars.len() != captures.scalars.len() || !captures.quantum.is_empty() {
			return Err(
				SemanticError::invalid("unexpected or missing template captures")
					.at(scalar_span(captures.scalars.len())),
			);
		}
		for (site, scalar) in self.scalars.iter().zip(captures.scalars.iter()) {
			if scalar.ty() != ScalarType::Float(FloatWidth::F64) {
				return Err(SemanticError::new(
					ErrorKind::Type,
					format!("capture {} requires a binary64 angle", site.position),
				)
				.at(site.span));
			}
		}
		for angle in captures.exact.values() {
			let nodes = angle
				.equivalence_work_estimate()
				.ok()
				.and_then(|n| usize::try_from(n).ok())
				.ok_or_else(|| SemanticError::budget("template angle work"))?;
			remaining.nodes = remaining
				.nodes
				.checked_sub(nodes)
				.ok_or_else(|| SemanticError::budget("template angle work"))?;
		}
		let bytes = captures.admit_storage(remaining.storage_bytes, scalar_span)?;
		reserve(&mut remaining, bytes)?;
		captures.check_exact(scalar_span)?;
		Ok(Binding {
			template: self,
			remaining,
			captures,
			handles,
		})
	}
}

/// A single invocation. The borrow prevents replacing either bank or its
/// declarations before the linker consumes them.
pub(super) struct Binding<'a> {
	template: &'a Unresolved,
	remaining: CompileLimits,
	captures: &'a Captures,
	handles: &'a [Argument],
}

impl Binding<'_> {
	pub(super) const fn captures(&self) -> &Captures {
		self.captures
	}

	pub(super) fn imports(&self) -> impl ExactSizeIterator<Item = (RegionId, &Callee)> {
		self.template
			.imports
			.iter()
			.zip(self.handles)
			.map(|(declaration, actual)| (declaration.region, &actual.callee))
	}
}

#[derive(Debug)]
pub(super) struct ScalarSite {
	pub(super) position: usize,
	span: Option<SourceSpan>,
}

// Capture IDs are source positions, while the scalar bank omits routine
// handles. Rebase before pruning so dead arms still have checked captures.
fn compact(
	program: &mut draft::Program,
	imports: &[compile::Import],
	limits: CompileLimits,
) -> Result<Vec<ScalarSite>, SemanticError> {
	let count = program
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.filter(|item| matches!(item.kind, draft::InstructionKind::Capture { .. }))
		.count();
	let positions = sum([count, imports.len()])?;
	if positions > limits.nodes
		|| count
			.checked_mul(size_of::<ScalarSite>())
			.is_none_or(|n| n > limits.storage_bytes)
	{
		return Err(SemanticError::budget("template capture positions"));
	}
	let mut previous = None;
	for import in imports {
		if import.capture >= positions || previous.is_some_and(|index| index >= import.capture) {
			return Err(SemanticError::invalid("invalid routine capture position").at(import.span));
		}
		previous = Some(import.capture);
	}
	let mut scalars = Vec::with_capacity(count);
	for item in program.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
		if let draft::InstructionKind::Capture { index, .. } = &mut item.kind {
			let offset = imports.partition_point(|import| import.capture < *index);
			if *index >= positions
				|| imports
					.get(offset)
					.is_some_and(|import| import.capture == *index)
			{
				return Err(SemanticError::invalid("invalid scalar capture position").at(item.span));
			}
			scalars.push(ScalarSite {
				position: *index,
				span: item.span,
			});
			*index = index
				.checked_sub(offset)
				.ok_or_else(|| SemanticError::invalid("invalid capture index"))?;
		}
	}
	scalars.sort_unstable_by_key(|site| site.position);
	if scalars
		.array_windows()
		.any(|[first, second]| first.position == second.position)
	{
		return Err(SemanticError::invalid("duplicate scalar capture position"));
	}
	Ok(scalars)
}

fn reserve(limits: &mut CompileLimits, bytes: usize) -> Result<(), SemanticError> {
	limits.storage_bytes = limits
		.storage_bytes
		.checked_sub(bytes)
		.ok_or_else(|| SemanticError::budget("template storage"))?;
	Ok(())
}

impl compile::Import {
	fn check_handle(
		&self,
		source: &compile::CheckedDraft,
		handle: &Declaration,
	) -> Result<(), SemanticError> {
		match handle {
			Declaration::Gate(gate) => {
				if let Some(required) = source.gates.exact_captures.get(&self.capture)
					&& matches!(gate, Callee::Numerical(_))
				{
					return Err(required.error_for("routine").at(self.span));
				}
				self.check(gate)?;
			}
			Declaration::Procedure(_)
				if !matches!(self.interface, compile::ImportInterface::Procedure) =>
			{
				return Err(
					SemanticError::new(ErrorKind::Type, "expected a gate handle").at(self.span),
				);
			}
			Declaration::Procedure(handle) => {
				let row = source
					.program
					.regions
					.get(self.region.index())
					.ok_or_else(|| SemanticError::invalid("missing procedure declaration"))?;
				let params = row.parameters.iter().map(|id| {
					let slot = source
						.program
						.slots
						.get(id.index())
						.ok_or_else(|| SemanticError::invalid("missing declared parameter"))?;
					Ok((&slot.ty, slot.reference, slot.mutable))
				});
				handle
					.check_signature(params, &row.result)
					.map_err(|error| error.at(self.span))?;
			}
		}
		Ok(())
	}

	fn check(&self, actual: &Callee) -> Result<(), SemanticError> {
		let (width, angles) = match actual {
			Callee::Unitary(handle) => (handle.num_qubits(), handle.num_angles()),
			Callee::Numerical(handle) => (handle.num_qubits(), handle.num_angles()),
		};
		let compile::ImportInterface::Gate {
			width: expected_width,
			angles: expected_angles,
		} = self.interface
		else {
			return Err(
				SemanticError::new(ErrorKind::Type, "expected a procedure handle").at(self.span),
			);
		};
		if width != expected_width || angles != expected_angles {
			return Err(SemanticError::new(
				ErrorKind::Type,
				format!(
					"routine capture has width {width} and angle count {angles}, expected width {expected_width} and angle count {expected_angles}",
				),
			)
			.at(self.span));
		}
		Ok(())
	}
}

fn decision_bytes(
	source: &compile::CheckedDraft,
	imports: &[compile::Import],
) -> Result<usize, SemanticError> {
	let decisions = sum([
		source.gates.branches.len(),
		source.gates.powers.len(),
		source.gates.exact_captures.len(),
	])?;
	// Allow a full tree node per decision and the live declaration table.
	sum([
		size_of::<Unresolved>(),
		size_of::<syntax::Module>(),
		size_of::<Vec<ScalarSite>>(),
		size_of::<[usize; 4]>(),
		size_of_val(imports),
		decisions
			.checked_mul(1024)
			.ok_or_else(|| SemanticError::budget("routine decisions"))?,
	])
}

/// One entry per external declaration, in source order. Only structured
/// calls can bind an effectful procedure.
#[derive(Debug)]
pub(super) enum Declaration {
	Gate(Callee),
	Procedure(crate::Routine<crate::Effectful>),
}

/// Structured builders supply separate scalar, payload and routine banks.
/// One scalar may be used at several sites. Do not compact source positions.
pub(super) fn structured(
	syntax: &syntax::Module,
	captures: &Captures,
	handles: &[Declaration],
	sources: &[SourceId],
	mut limits: CompileLimits,
) -> Result<crate::routine::link::Linked, SemanticError> {
	let (syntax_bytes, _) = admit_syntax(syntax, limits)?;
	reserve(
		&mut limits,
		sum([syntax_bytes, size_of_val(captures), size_of_val(handles)])?,
	)?;
	let mut remaining = limits;
	let retained = captures.admit_storage(remaining.storage_bytes, |_| None)?;
	reserve(
		&mut remaining,
		sum([retained, size_of::<RetainedStorage>()])?,
	)?;
	let mut storage = RetainedStorage::default();
	// A local payload and an imported definition can share a matrix.
	for payload in captures.quantum.values() {
		reserve(&mut remaining, payload.storage_walk_bytes())?;
		remaining.nodes = remaining
			.nodes
			.checked_sub(payload.storage_walk_work())
			.ok_or_else(|| SemanticError::budget("payload storage walk"))?;
		storage
			.payload(payload)
			.map_err(|_| SemanticError::budget("payload storage"))?;
	}
	for handle in handles {
		remaining = match handle {
			Declaration::Gate(gate) => gate.reserve(&mut storage, remaining)?,
			Declaration::Procedure(handle) => handle.reserve_import(&mut storage, remaining)?,
		};
	}
	drop(storage);
	let (source, declarations) = compile::source(syntax, remaining)?;
	let decisions = decision_bytes(&source, &declarations)?;
	reserve(&mut remaining, decisions)?;
	reserve(&mut limits, decisions)?;
	if handles.len() != declarations.len() {
		return Err(SemanticError::invalid("wrong number of routine captures"));
	}
	for (position, (declaration, handle)) in declarations.iter().zip(handles).enumerate() {
		if declaration.capture != position {
			return Err(
				SemanticError::invalid("wrong routine capture position").at(declaration.span)
			);
		}
		declaration.check_handle(&source, handle)?;
	}
	let source = source.promote(remaining)?;
	let imports = declarations.iter().map(|d| d.region).zip(handles);
	resolve::publish(
		source.program,
		&source.gates,
		captures,
		imports,
		source_ids(syntax, sources),
		remaining,
		limits,
	)
}

pub(super) fn source_ids<'a>(
	syntax: &'a syntax::Module,
	reserved: &'a [SourceId],
) -> impl Iterator<Item = SourceId> + 'a {
	reserved
		.iter()
		.copied()
		.chain(syntax.statements.iter().flat_map(|statement| {
			let capture = match &statement.kind {
				syntax::StatementKind::Routine { capture_span, .. } => *capture_span,
				_ => None,
			};
			statement
				.span
				.into_iter()
				.chain(capture)
				.map(SourceSpan::source)
		}))
}
