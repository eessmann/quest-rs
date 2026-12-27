//! Constructed program stage and checked source/token admission.
use super::{
	CompilationEvidence, CompileLimits, FiniteSourceEvidence, InputSpecialization, Program,
	ScalarValue, SourceId, SourceMap, SourceSnapshot, TypedModule, Verified, semantic, ssa,
	storage, syntax,
};
use crate::LanguageError;
use std::sync::Arc;

/// Admitted structured source with captures evaluated during Rust construction.
#[derive(Debug, Clone)]
pub struct Constructed {
	pub(super) typed: TypedModule,
	pub(super) origin: Option<Arc<crate::BoundRegion>>,
	pub(super) embedded_origins: Vec<Arc<crate::BoundRegion>>,
	pub(super) artifact_sources: Vec<FiniteSourceEvidence>,
	pub(super) artifact_publishers: Vec<ssa::SnapshotId>,
	pub(super) compilation_evidence: Vec<CompilationEvidence>,
	pub(super) specializations: Vec<InputSpecialization>,
	pub(super) captures: Arc<[ScalarValue]>,
	pub(super) exact_captures: Arc<std::collections::BTreeMap<usize, crate::Angle>>,
	pub(super) payloads: Arc<std::collections::BTreeMap<usize, crate::QuantumPayload>>,
	pub(super) oracles: Arc<std::collections::BTreeMap<usize, crate::OracleFragment>>,
	pub(super) sources: SourceMap,
	pub(super) locations: Arc<[MacroLocation]>,
}
/// Compiler coordinates retained when the enclosing Rust source text is unavailable.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MacroLocation {
	pub span: quest_language::SourceSpan,
	pub file: String,
	pub line: usize,
	pub column: usize,
}
impl Program<Constructed> {
	/// Parse a self-contained source. Includes use the explicit `quest_language::qasm` resolver.
	///
	/// # Errors
	/// Rejects syntax, semantic and source-budget violations.
	pub fn parse(source: &str, name: impl Into<String>) -> Result<Self, LanguageError> {
		if source.len() > syntax::ParseLimits::default().source_bytes {
			return Err(LanguageError::Budget("source bytes"));
		}
		let snapshot = SourceSnapshot::new(SourceId::new(1), name, source);
		let mut sources = SourceMap::default();
		sources.insert(snapshot.clone())?;
		let module = syntax::parse_source(&snapshot).map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Parsing, sources.clone()),
			))
		})?;
		let typed = semantic::admit(module, CompileLimits::default()).map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Admission, sources.clone()),
			))
		})?;
		Ok(Self {
			state: Constructed {
				typed,
				origin: None,
				embedded_origins: Vec::new(),
				artifact_sources: Vec::new(),
				artifact_publishers: Vec::new(),
				compilation_evidence: Vec::new(),
				specializations: Vec::new(),
				captures: Arc::from([]),
				exact_captures: Arc::default(),
				payloads: Arc::default(),
				oracles: Arc::default(),
				sources,
				locations: Arc::from([]),
			},
		})
	}
	/// Construct from shared tokens emitted by the Rust frontend.
	///
	/// # Errors
	/// Rejects invalid tokens, types, captures or resource limits.
	pub fn from_tokens(
		tokens: &[syntax::Token],
		captures: Vec<ScalarValue>,
	) -> Result<Self, LanguageError> {
		Self::from_frontend(tokens, captures, SourceMap::default(), Vec::new())
	}
	/// Admit shared frontend tokens and their immutable source metadata.
	///
	/// # Errors
	/// Rejects invalid grammar, semantics and source or capture budgets.
	pub fn from_frontend(
		tokens: &[syntax::Token],
		captures: Vec<ScalarValue>,
		sources: SourceMap,
		locations: Vec<MacroLocation>,
	) -> Result<Self, LanguageError> {
		let module =
			syntax::parse_tokens(tokens, syntax::ParseLimits::default()).map_err(|error| {
				let diagnostic =
					error.into_diagnostic(quest_language::Stage::Parsing, sources.clone());
				LanguageError::Diagnostic(Box::new(MacroLocation::attach(diagnostic, &locations)))
			})?;
		let typed =
			quest_language::qasm::admit_expanded(module, &sources, CompileLimits::default())
				.map_err(|diagnostic| {
					LanguageError::Diagnostic(Box::new(MacroLocation::attach(
						*diagnostic,
						&locations,
					)))
				})?;
		Ok(Self {
			state: Constructed {
				typed,
				origin: None,
				embedded_origins: Vec::new(),
				artifact_sources: Vec::new(),
				artifact_publishers: Vec::new(),
				compilation_evidence: Vec::new(),
				specializations: Vec::new(),
				captures: captures.into(),
				exact_captures: Arc::default(),
				payloads: Arc::default(),
				oracles: Arc::default(),
				sources,
				locations: locations.into(),
			},
		})
	}
	#[must_use]
	pub fn from_template(
		typed: TypedModule,
		captures: Vec<ScalarValue>,
		sources: SourceMap,
		locations: Vec<MacroLocation>,
	) -> Self {
		Self {
			state: Constructed {
				typed,
				origin: None,
				embedded_origins: Vec::new(),
				artifact_sources: Vec::new(),
				artifact_publishers: Vec::new(),
				compilation_evidence: Vec::new(),
				specializations: Vec::new(),
				captures: captures.into(),
				exact_captures: Arc::default(),
				payloads: Arc::default(),
				oracles: Arc::default(),
				sources,
				locations: locations.into(),
			},
		}
	}
	#[must_use]
	pub fn from_typed(typed: TypedModule, sources: SourceMap) -> Self {
		Self {
			state: Constructed {
				typed,
				origin: None,
				embedded_origins: Vec::new(),
				artifact_sources: Vec::new(),
				artifact_publishers: Vec::new(),
				compilation_evidence: Vec::new(),
				specializations: Vec::new(),
				captures: Arc::from([]),
				exact_captures: Arc::default(),
				payloads: Arc::default(),
				oracles: Arc::default(),
				sources,
				locations: Arc::from([]),
			},
		}
	}
	/// Attach explicit mathematical capture evidence without reinterpreting QASM floats.
	#[must_use]
	pub fn with_angle_captures(
		mut self,
		captures: std::collections::BTreeMap<usize, crate::Angle>,
	) -> Self {
		self.state.exact_captures = Arc::new(captures);
		self
	}
	/// Attach numerical effect payloads; verification checks every referenced interface.
	#[must_use]
	pub(crate) fn with_quantum_payloads(
		mut self,
		payloads: std::collections::BTreeMap<usize, crate::QuantumPayload>,
	) -> Self {
		self.state.payloads = Arc::new(payloads);
		self
	}
	/// Bind immutable oracle payloads to language-local capture identities.
	/// # Errors
	/// Rejects missing captures. The consuming `verify` stage checks declared arity
	/// against the bound payload before publishing an executable program.
	pub fn with_oracles(
		mut self,
		oracles: std::collections::BTreeMap<usize, crate::OracleFragment>,
	) -> Result<Self, LanguageError> {
		for statement in &self.state.typed.syntax().statements {
			if let syntax::StatementKind::Oracle { capture, .. } = statement.kind
				&& !oracles.contains_key(&capture)
			{
				return Err(LanguageError::Capture { index: capture });
			}
		}
		self.state.oracles = Arc::new(oracles);
		Ok(self)
	}
	#[must_use]
	pub const fn typed(&self) -> &TypedModule {
		&self.state.typed
	}
	#[must_use]
	pub fn locations(&self) -> &[MacroLocation] {
		&self.state.locations
	}
	/// Publish a verified executable SSA graph after checking bound captures.
	///
	/// # Errors
	/// Rejects malformed SSA and missing or incompatible capture values.
	#[expect(
		clippy::too_many_lines,
		reason = "Validate captures, evidence and SSA as one publication transaction"
	)]
	pub fn verify(self) -> Result<Program<Verified>, LanguageError> {
		let Constructed {
			typed,
			origin,
			embedded_origins,
			artifact_sources,
			artifact_publishers,
			compilation_evidence,
			specializations,
			captures,
			exact_captures,
			payloads,
			oracles,
			sources,
			locations,
		} = self.state;
		let retained_ir = typed.retained_bytes().map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Verification, sources.clone()),
			))
		})?;
		if retained_ir > CompileLimits::default().storage_bytes {
			return Err(LanguageError::Diagnostic(Box::new(
				LanguageError::Budget("retained semantic IR")
					.into_diagnostic(quest_language::Stage::Verification, sources),
			)));
		}
		let (syntax, program) = typed.into_verified_parts().map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Verification, sources.clone()),
			))
		})?;
		for (index, angle) in exact_captures.iter() {
			let expected = angle.evaluate(&std::collections::BTreeMap::new())?;
			let scalar = captures
				.get(*index)
				.ok_or(LanguageError::Capture { index: *index })?;
			let value = scalar.to_f64()?;
			if value.to_bits() != expected.to_bits() {
				return Err(LanguageError::Capture { index: *index });
			}
		}
		for instruction in program
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
		{
			if let ssa::InstructionKind::Payload { capture, .. } = &instruction.kind {
				let payload = payloads
					.get(capture)
					.ok_or(LanguageError::Capture { index: *capture })?;
				if payload.num_wires() != instruction.linear_operands.len() {
					return Err(LanguageError::Capture { index: *capture });
				}
			}
		}
		for region in &program.program().regions {
			if let Some(id) = &region.oracle {
				let fragment = oracles
					.get(&id.index())
					.ok_or_else(|| LanguageError::Capture { index: id.index() })?;
				if fragment.num_qubits() != region.parameters.len() {
					return Err(LanguageError::Capture { index: id.index() });
				}
			}
		}
		let syntax = Arc::new(syntax);
		for instruction in program
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
		{
			if let ssa::InstructionKind::Capture { index, ty } = &instruction.kind {
				let capture = captures.get(*index).ok_or_else(|| {
					let mut diagnostic = LanguageError::Capture { index: *index }
						.into_diagnostic(quest_language::Stage::Verification, sources.clone());
					diagnostic.occurrence = instruction.span;
					LanguageError::Diagnostic(Box::new(MacroLocation::attach(
						diagnostic, &locations,
					)))
				})?;
				if ty != &ssa::Type::Scalar(capture.ty()) {
					let mut diagnostic = LanguageError::Capture { index: *index }
						.into_diagnostic(quest_language::Stage::Verification, sources.clone());
					diagnostic.occurrence = instruction.span;
					return Err(LanguageError::Diagnostic(Box::new(MacroLocation::attach(
						diagnostic, &locations,
					))));
				}
			}
		}
		let mut result = Program {
			state: Verified {
				walk: storage::StorageWalk::default(),
				origin_snapshot: program.snapshot(),
				provenance: crate::PortableProvenance::unchanged(
					crate::OptimizerSnapshot::Structured(program.snapshot()),
				),
				program,
				origin,
				embedded_origins,
				artifact_sources,
				artifact_publishers,
				compilation_evidence,
				specializations,
				syntax,
				captures,
				exact_captures,
				payloads,
				oracles,
				sources,
				locations,
				retained_ir,
			},
		};
		result.refresh_evidence()?;
		result.refresh_walk();
		Ok(result)
	}
	/// Verify and compile a constructed program in one hop into a strictly
	/// target-free `Program<Executable>`.
	/// # Errors
	/// Rejects invalid source, capture, SSA, or dispatch publication failures.
	pub fn compile(self) -> Result<Program<super::Executable>, LanguageError> {
		self.verify()?.compile()
	}
	/// Verify a constructed target program emitted by `TargetRegion::into_target_program`.
	pub(crate) fn verify_target_internal(self) -> Result<Program<Verified>, LanguageError> {
		self.verify()
	}
}
impl MacroLocation {
	pub(crate) fn attach(
		mut diagnostic: quest_language::Diagnostic,
		locations: &[Self],
	) -> quest_language::Diagnostic {
		if diagnostic.labels.is_empty()
			&& let Some(span) = diagnostic.occurrence
		{
			if diagnostic.sources.slice(span).is_ok() {
				diagnostic.labels.push(quest_language::diagnostic::Label {
					span,
					style: quest_language::diagnostic::LabelStyle::Primary,
					message: diagnostic.message.clone(),
				});
			} else if let Some(location) = locations.iter().find(|location| location.span == span) {
				diagnostic.notes.push(format!(
					"Rust source location: {}:{}:{}",
					location.file, location.line, location.column
				));
			}
		}
		diagnostic
	}
}

impl Program<Constructed> {
	pub(crate) fn with_embedded_origins(mut self, regions: Vec<Arc<crate::BoundRegion>>) -> Self {
		self.state.embedded_origins = regions;
		self
	}
	pub(crate) fn with_origin(mut self, region: crate::BoundRegion) -> Self {
		self.state.origin = Some(Arc::new(region));
		self
	}
}

#[cfg(test)]
mod tests {
	use super::{Constructed, LanguageError, Program};
	use crate::{BoundGate, MatrixPolicy, QuantumPayload};
	use googletest::prelude::*;
	use quest_language::semantic::{CompileLimits, builder::Builder};
	#[gtest]
	fn a_single_payload_must_match_its_bound_matrix_width() -> Result<()> {
		let mut builder = Builder::new()?;
		let wires = [builder.qubit("q", 1)?, builder.qubit("r", 1)?];
		builder.payload(0, &wires)?;
		let typed = builder.finish(CompileLimits::default())?;
		let payload = QuantumPayload::Matrix {
			matrix: BoundGate::X.matrix(MatrixPolicy::default())?,
			control_states: super::Arc::default(),
		};
		let publication = Program::<Constructed>::from_typed(typed, super::SourceMap::default())
			.with_quantum_payloads([(0, payload)].into());
		verify_true!(matches!(
			publication.verify(),
			Err(LanguageError::Capture { index: 0 })
		))
	}
}
