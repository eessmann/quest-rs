//! Opaque common input for a single preparation. Equality supplies no
//! execution authority. The checked publications remain with their owners.
use super::{Callee, Coherent, Entry, NumericalOperator, Routine, RoutineKind};
use crate::routine::{BoundInvocation, finite::storage::Ordinals, link::Lineage};
use crate::{
	semantic::{CompileLimits, SemanticError, template::Invocation},
	ssa::{
		VerifiedRoutineProgram,
		storage::{Output, Writer},
	},
};
use sha2::{Digest as _, Sha256};

/// One borrowed contribution to a shared identity scope.
pub struct Checked<'a>(Root<'a>);

#[derive(Clone, Copy)]
enum Root<'a> {
	Program(&'a VerifiedRoutineProgram),
	Routine(&'a Entry, RoutineKind),
	Bound(&'a BoundInvocation),
	Original(&'a Invocation),
	Matrix(&'a NumericalOperator),
}

impl<'a> Checked<'a> {
	#[must_use]
	pub const fn program(program: &'a VerifiedRoutineProgram) -> Self {
		Self(Root::Program(program))
	}

	/// Include the entire retained definition and the capability of this view.
	#[must_use]
	pub const fn routine<K: Coherent>(handle: &'a Routine<K>) -> Self {
		Self(Root::Routine(&handle.entry, K::KIND))
	}

	/// Include original symbolic arguments and their checked bound targets.
	#[must_use]
	pub const fn bound(call: &'a BoundInvocation) -> Self {
		Self(Root::Bound(call))
	}

	/// The original linked program, including unused declaration aliases.
	#[must_use]
	pub const fn original(source: &'a Invocation) -> Self {
		Self(Root::Original(source))
	}

	/// Share allocation ordinals across checked captures and physical operands.
	#[must_use]
	pub const fn matrix(matrix: &'a NumericalOperator) -> Self {
		Self(Root::Matrix(matrix))
	}
}

/// SHA-256 of the preparation stream, including the runtime's framing.
#[derive(Default)]
pub struct Digest(Sha256);

impl Digest {
	/// Add bytes framed by the runtime.
	pub fn update(&mut self, bytes: &[u8]) {
		self.0.update(bytes);
	}

	/// Add all related roots together in encounter order. Return the
	/// encoded length and remaining allowance after dropping all scratch.
	///
	/// # Errors
	/// If a limit is exhausted, reject preparation and discard the digest.
	pub fn checked<'a>(
		&mut self,
		roots: impl IntoIterator<Item = Checked<'a>>,
		limits: CompileLimits,
	) -> Result<(usize, CompileLimits), SemanticError> {
		let mut sink = Sink {
			digest: self,
			written: 0,
		};
		let nodes = {
			let mut scope = Scope {
				writer: Writer::agreement(&mut sink, limits)?,
				histories: Ordinals::default(),
			};
			scope.writer.bytes(b"quest.checked\0")?;
			for Checked(root) in roots {
				scope.add(root)?;
			}
			scope.writer.tag(0)?;
			scope.writer.budget.0.nodes
		};
		Ok((sink.written, CompileLimits { nodes, ..limits }))
	}

	#[must_use]
	pub fn finalize(self) -> [u8; 32] {
		self.0.finalize().into()
	}
}

/// Every referenced allocation is borrowed for the whole comparison.
struct Scope<'p, W> {
	writer: Writer<'p, W>,
	histories: Ordinals,
}

impl<'p, W: Output> Scope<'p, W> {
	fn lineage(&mut self, lineage: Option<&'p Lineage>) -> Result<(), SemanticError> {
		self.writer.optional(lineage, |w, source| {
			if w.first_allocation(source)? {
				source.contribute(w, &mut self.histories)?;
			}
			Ok(())
		})
	}

	fn entry(&mut self, entry: &'p Entry, kind: RoutineKind) -> Result<(), SemanticError> {
		self.writer.program(&entry.owner)?;
		self.writer
			.optional(entry.history.as_ref(), |w, h| self.histories.history(w, h))?;
		self.lineage(entry.lineage.as_deref())?;
		self.writer.index(entry.id.index())?;
		self.writer.kind(kind)?;
		self.writer.index(entry.width)?;
		self.writer.index(entry.angles)
	}

	fn add(&mut self, root: Root<'p>) -> Result<(), SemanticError> {
		match root {
			Root::Program(program) => {
				self.writer.tag(1)?;
				self.writer.program(program)
			}
			Root::Routine(entry, kind) => {
				self.writer.tag(2)?;
				self.entry(entry, kind)?;
				self.writer
					.optional(entry.controls.as_deref(), |w, signs| {
						if w.first_allocation(signs)? {
							w.list(signs, |w, &sign| w.sign(sign))?;
						}
						Ok(())
					})?;
				self.writer.flag(entry.adjoint)?;
				self.writer.index(entry.repeat.get())
			}
			Root::Bound(bound) => {
				self.writer.tag(3)?;
				let call = bound.symbolic();
				let entry = match call.handle() {
					Callee::Unitary(handle) => &handle.entry,
					Callee::Numerical(handle) => &handle.entry,
				};
				self.entry(entry, call.kind())?;
				self.binding(bound)
			}
			Root::Original(source) => {
				self.writer.tag(4)?;
				self.writer.program(source.verified())?;
				self.writer
					.list(source.declarations(), |w, id| w.index(id.index()))?;
				self.lineage(source.lineage())
			}
			Root::Matrix(matrix) => {
				self.writer.tag(5)?;
				self.writer.operator(matrix)
			}
		}
	}

	fn binding(&mut self, bound: &'p BoundInvocation) -> Result<(), SemanticError> {
		let w = &mut self.writer;
		let call = bound.symbolic();
		if w.first_allocation(call.targets())? {
			w.list(call.targets(), |w, wire| w.index(wire.index()))?;
		}
		if w.first_allocation(call.controls())? {
			w.list(call.controls(), |w, control| {
				w.index(control.qubit().index())?;
				w.sign(control.state())
			})?;
		}
		w.flag(call.is_adjoint())?;
		w.index(call.repeat().get())?;
		if w.first_allocation(call.angles())? {
			w.actuals(call.caller(), call.angles())?;
		}
		if w.first_allocation(bound.resolved())? {
			w.count(bound.arguments().len())?;
			for (radians, target) in bound.arguments() {
				w.bound(radians, Some(target))?;
			}
		}
		Ok(())
	}
}

struct Sink<'a> {
	digest: &'a mut Digest,
	written: usize,
}

impl std::io::Write for Sink<'_> {
	fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
		self.written = self
			.written
			.checked_add(bytes.len())
			.ok_or_else(|| std::io::Error::other("common input length overflow"))?;
		self.digest.update(bytes);
		Ok(bytes.len())
	}

	fn flush(&mut self) -> std::io::Result<()> {
		Ok(())
	}
}
