//! Admitted typed modules and the `admit` entry point.
use super::{CompileLimits, SemanticError, compile, preflight, retained};
use crate::{diagnostic::ResourceKind, ssa, syntax};

/// Admitted structured syntax plus a typed candidate; construction is private.
///
/// ```compile_fail
/// use quest_language::{semantic::{TypedModule, CompileLimits}, ssa::Program, syntax::Module};
/// fn forge(syntax: Module, program: Program) -> TypedModule {
///     TypedModule { syntax, program, limits: CompileLimits::default() }
/// }
/// ```
///
/// Admission is consumed when transferring to verified execution.
///
/// ```compile_fail
/// use quest_language::semantic::TypedModule;
/// fn reuse(module: TypedModule) {
///     let _ = module.into_ssa();
///     let _ = module.syntax();
/// }
/// ```
#[derive(Debug, Clone)]
pub struct TypedModule {
	pub(super) syntax: syntax::Module,
	pub(super) program: ssa::VerifiedProgram,
}
impl TypedModule {
	/// Admit a compiled executable separately from its immutable source-export syntax.
	/// Source is independently admitted for well-formedness; executable SSA is independently
	/// verified and retained verbatim, since optimization may change it.
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn from_compiled_parts(
		source: syntax::Module,
		program: ssa::Program,
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		let source = admit(source, limits)?.syntax;
		let program = program.verify(limits)?;
		let module = Self {
			syntax: source,
			program,
		};
		if module.retained_bytes()? > limits.storage_bytes {
			return Err(SemanticError::budget("compiled artifact storage"));
		}
		Ok(module)
	}

	#[must_use]
	pub const fn syntax(&self) -> &syntax::Module {
		&self.syntax
	}
	/// Owned bytes including nested allocation capacities; excludes allocator overhead and source snapshots.
	///
	/// # Errors
	/// Returns a resource error if byte accounting overflows.
	pub fn retained_bytes(&self) -> Result<usize, SemanticError> {
		use retained::Heap as _;
		retained::sum([
			std::mem::size_of::<Self>(),
			self.syntax.heap()?,
			self.program.heap()?,
		])
	}
	/// Move the export authority and verified executable representation without cloning.
	///
	/// # Errors
	/// This transfer is infallible; admission has already verified this immutable SSA.
	pub fn into_verified_parts(
		self,
	) -> Result<(syntax::Module, ssa::VerifiedProgram), SemanticError> {
		Ok((self.syntax, self.program))
	}
	/// Consume admission and transfer the already verified executable SSA.
	///
	/// # Errors
	/// This transfer is infallible; mutation requires leaving the verified representation.
	pub fn into_ssa(self) -> Result<ssa::VerifiedProgram, SemanticError> {
		Ok(self.program)
	}
}
/// Admit scoped, typed structured syntax and construct its executable representation.
///
/// # Errors
/// Rejects unsupported constructs, invalid types, invalid control flow and budget excesses.
pub fn admit(module: syntax::Module, limits: CompileLimits) -> Result<TypedModule, SemanticError> {
	admit_syntax(&module, limits)?;
	let source = compile::compile(&module, limits)?;
	// An untyped captured body supplies no evidence of an exact inverse.
	if let Some(requirement) = source.gates.exact_captures.values().next() {
		return Err(requirement.numerical_error());
	}
	let program = super::linear::promote(source.program, limits)?;
	let program = program.verify(limits)?;
	Ok(TypedModule {
		syntax: module,
		program,
	})
}

pub(super) fn admit_syntax(
	module: &syntax::Module,
	limits: CompileLimits,
) -> Result<(usize, usize), SemanticError> {
	use retained::Heap as _;
	let nodes = preflight::check(module, limits)?;
	let syntax_bytes = retained::sum([std::mem::size_of::<syntax::Module>(), module.heap()?])?;
	if syntax_bytes > limits.storage_bytes {
		return Err(SemanticError::limit(
			ResourceKind::StorageBytes,
			syntax_bytes,
			limits.storage_bytes,
			"retained syntax exceeds storage budget",
		));
	}
	Ok((syntax_bytes, nodes))
}
