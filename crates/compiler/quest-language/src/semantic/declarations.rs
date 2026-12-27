//! Check declarations on the source draft before any imports are linked.
#[cfg(test)]
mod tests;

use crate::{
	Routine, SourceSpan, Unitary,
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

/// The constraint emitted at the Rust capture expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Requirement {
	Unitary,
	Coherent,
}

/// The constructor records the Rust constraint used before erasure. A
/// caller cannot present a weakened handle as a unitary obligation.
pub(super) struct Argument {
	position: usize,
	requirement: Requirement,
	callee: Callee,
}

impl Argument {
	pub(super) const fn unitary(position: usize, handle: Routine<Unitary>) -> Self {
		Self {
			position,
			requirement: Requirement::Unitary,
			callee: Callee::Unitary(handle),
		}
	}

	pub(super) const fn coherent(position: usize, callee: Callee) -> Self {
		Self {
			position,
			requirement: Requirement::Coherent,
			callee,
		}
	}
}

pub(super) struct Unresolved {
	syntax: syntax::Module,
	source: compile::CheckedDraft,
	imports: Vec<compile::Import>,
	scalars: Vec<ScalarSite>,
	limits: CompileLimits,
}

impl Unresolved {
	pub(super) fn admit(
		syntax: syntax::Module,
		mut limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		let syntax_bytes = admit_syntax(&syntax, limits)?;
		reserve(&mut limits, syntax_bytes)?;
		let (mut source, imports) = compile::source(&syntax, limits)?;
		let decisions = sum([
			source.gates.branches.len(),
			source.gates.powers.len(),
			source.gates.exact_captures.len(),
		])?;
		// Allow a full tree node per decision and the live declaration table.
		reserve(
			&mut limits,
			sum([
				size_of::<Self>(),
				size_of_val(imports.as_slice()),
				decisions
					.checked_mul(1024)
					.ok_or_else(|| SemanticError::budget("routine decisions"))?,
			])?,
		)?;
		let scalars = compact(&mut source.program, &imports, limits)?;
		reserve(&mut limits, size_of_val(scalars.as_slice()))?;
		let source = source.promote(limits)?;
		reserve(&mut limits, source.program.heap()?)?;
		Ok(Self {
			syntax,
			source,
			imports,
			scalars,
			limits,
		})
	}

	pub(super) const fn syntax(&self) -> &syntax::Module {
		&self.syntax
	}

	pub(super) fn requirements(&self) -> impl Iterator<Item = (usize, Requirement)> {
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
			let (width, angles) = match &actual.callee {
				Callee::Unitary(handle) => (handle.num_qubits(), handle.num_angles()),
				Callee::Numerical(handle) => (handle.num_qubits(), handle.num_angles()),
			};
			if width != declaration.width || angles != declaration.angles {
				return Err(SemanticError::new(
					ErrorKind::Type,
					format!(
						"routine capture expects {} wires and {} angles, got {width} wires and {angles} angles",
						declaration.width, declaration.angles,
					),
				)
				.at(declaration.span));
			}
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
		captures.admit_storage(remaining.storage_bytes, scalar_span)?;
		captures.check_exact(scalar_span)?;
		Ok(Binding {
			template: self,
			captures,
			handles,
		})
	}
}

/// A single invocation. The borrow prevents replacing either bank or its
/// declarations before the linker consumes them.
pub(super) struct Binding<'a> {
	template: &'a Unresolved,
	captures: &'a Captures,
	handles: &'a [Argument],
}

impl Binding<'_> {
	pub(super) const fn captures(&self) -> &Captures {
		self.captures
	}

	pub(super) fn imports(&self) -> impl Iterator<Item = (RegionId, &Callee)> {
		self.template
			.imports
			.iter()
			.zip(self.handles)
			.map(|(declaration, actual)| (declaration.region, &actual.callee))
	}
}

struct ScalarSite {
	position: usize,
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
