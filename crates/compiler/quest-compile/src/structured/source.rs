//! The original checked source accompanies the current execution snapshot.

use super::{CompileLimits, MacroLocation, SourceMap, ssa, syntax};
use crate::{
	LanguageError,
	classical::{OptimizationLimits, OptimizationReport},
};
use quest_language::semantic::SemanticError;
use quest_language::semantic::{
	builder::Builder,
	template::{self, Files},
};
use std::sync::Arc;

/// A source with unresolved import and scalar obligations. Only the
/// actual arguments of an invocation can discharge them.
pub struct Template {
	input: template::Unresolved,
	files: Arc<Files>,
}

// Keep the pinned-library check and both diagnostic stages together for
// cached templates and for tokens supplied directly to the compiler.
pub(super) fn admit_tokens<T>(
	tokens: &[syntax::Token],
	sources: &SourceMap,
	locations: &[MacroLocation],
	limits: CompileLimits,
	admit: fn(syntax::Module, &SourceMap, CompileLimits) -> quest_language::qasm::Result<T>,
) -> Result<T, LanguageError> {
	let located = |diagnostic| {
		LanguageError::Diagnostic(Box::new(MacroLocation::attach(diagnostic, locations)))
	};
	let syntax = syntax::parse_tokens(tokens, syntax::ParseLimits::default()).map_err(|error| {
		located(error.into_diagnostic(quest_language::Stage::Parsing, sources.clone()))
	})?;
	admit(syntax, sources, limits).map_err(|diagnostic| located(*diagnostic))
}

impl Template {
	/// # Errors
	/// Rejects malformed or oversized source before caching the unresolved draft.
	pub fn load(
		tokens: &[syntax::Token],
		sources: SourceMap,
		locations: Vec<MacroLocation>,
	) -> Result<Self, LanguageError> {
		let (files, limits) = Files::new(sources, locations, CompileLimits::default())?;
		let input = admit_tokens(
			tokens,
			files.sources(),
			files.locations(),
			limits,
			quest_language::qasm::admit_template,
		)?;
		Ok(Self { input, files })
	}

	pub(crate) fn bind(
		&self,
		captures: &ssa::Captures,
		handles: &[template::Argument],
	) -> Result<Invocation, LanguageError> {
		let Self { input, files } = self;
		// The frontend can supply tokens before supplying any scalar values.
		// Report a missing expression here, with its original position.
		if let Some((index, span)) = input.scalar_site(captures.scalars.len()) {
			let mut diagnostic = LanguageError::Capture { index }
				.into_diagnostic(quest_language::Stage::Verification, files.sources().clone());
			diagnostic.occurrence = span;
			return Err(LanguageError::Diagnostic(Box::new(MacroLocation::attach(
				diagnostic,
				files.locations(),
			))));
		}
		let bound = input.invoke(captures, handles, files);
		Invocation::checked(bound, files)
	}
}

/// A verified program can change during optimization. The declaration
/// correspondence applies only to the original independent publication.
#[derive(Debug, Clone)]
pub struct Invocation {
	original: Arc<template::Invocation>,
	execution: ssa::VerifiedRoutineProgram,
}

impl Invocation {
	/// Keep the checked editions together. There is no constructor from
	/// arbitrary verified programs or from a replacement capture bank.
	pub(super) fn load_program<'a>(
		bytes: &[u8],
		bindings: impl IntoIterator<
			Item = (
				&'a str,
				&'a ssa::Type,
				&'a [quest_language::classical::ScalarValue],
			),
		>,
		limits: CompileLimits,
		matrices: crate::MatrixPolicy,
	) -> Result<(Self, CompileLimits), SemanticError> {
		let (original, execution, remaining) =
			template::Invocation::load_program(bytes, bindings, limits, matrices)?;
		Ok((
			Self {
				original,
				execution,
			},
			remaining,
		))
	}

	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn optimize_classical(
		&self,
		mut limits: OptimizationLimits,
	) -> Result<(Self, OptimizationReport), SemanticError> {
		limits.compile.storage_bytes = limits.compile.storage_bytes.min(limits.storage_bytes);
		limits.compile = self.edit_limits(limits.compile)?;
		limits.storage_bytes = limits.compile.storage_bytes;
		self.transform(|owner| crate::classical::optimize_routines(owner, limits))
	}

	// The pass charges its live input. The source shares that entire owner
	// initially, then only its immutable capture bank after the first edit.
	pub(super) fn edit_limits(
		&self,
		limits: CompileLimits,
	) -> Result<CompileLimits, SemanticError> {
		let original = self.original.verified();
		let (walk, shared) = if original.snapshot() == self.execution.snapshot() {
			(limits, original.retained_bytes())
		} else {
			(
				crate::classical::reserve(limits, crate::classical::table_bytes(&self.execution)?)?,
				original.capture_bytes(),
			)
		};
		let retained = self.original.retained_bytes(walk)?;
		let extra = retained
			.checked_sub(shared)
			.and_then(|n| n.checked_add(size_of::<Self>()))
			.ok_or_else(|| SemanticError::budget("retained source storage"))?;
		crate::classical::reserve(limits, extra)
	}

	/// A pass can replace only the execution publication. Keep the original
	/// checked owner and all source coordinates available on either outcome.
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(super) fn transform<R, E>(
		&self,
		pass: impl FnOnce(&ssa::VerifiedRoutineProgram) -> Result<(ssa::VerifiedRoutineProgram, R), E>,
	) -> Result<(Self, R), E> {
		let (execution, result) = pass(&self.execution)?;
		Ok((
			Self {
				original: Arc::clone(&self.original),
				execution,
			},
			result,
		))
	}

	pub(crate) fn structured(
		builder: Builder,
		captures: &ssa::Captures,
		sources: SourceMap,
		locations: Vec<MacroLocation>,
		limits: CompileLimits,
	) -> Result<Self, LanguageError> {
		let (files, limits) = Files::new(sources, locations, limits)?;
		let bound = template::Invocation::structured(builder, captures, &files, limits);
		Self::checked(bound, &files)
	}

	fn checked(
		bound: Result<template::Invocation, quest_language::semantic::SemanticError>,
		files: &Files,
	) -> Result<Self, LanguageError> {
		let original = bound.map_err(|error| {
			// Source-free builders report the semantic error directly. Keep
			// located frontend failures renderable after the template is gone.
			if error.span.is_none()
				&& files.sources().iter().next().is_none()
				&& files.locations().is_empty()
			{
				return LanguageError::Semantic(error);
			}
			let diagnostic =
				error.into_diagnostic(quest_language::Stage::Verification, files.sources().clone());
			LanguageError::Diagnostic(Box::new(MacroLocation::attach(
				diagnostic,
				files.locations(),
			)))
		})?;
		Ok(Self {
			execution: original.verified().clone(),
			original: Arc::new(original),
		})
	}

	/// Transfer the source authority and independently replaceable verified
	/// snapshot to the next compiler stage without relinking either.
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn into_parts(self) -> (Arc<template::Invocation>, ssa::VerifiedRoutineProgram) {
		(self.original, self.execution)
	}

	#[must_use]
	pub fn original(&self) -> &template::Invocation {
		&self.original
	}

	#[must_use]
	pub const fn verified(&self) -> &ssa::VerifiedRoutineProgram {
		&self.execution
	}

	#[must_use]
	pub fn syntax(&self) -> &syntax::Module {
		self.original.syntax()
	}

	#[must_use]
	pub fn sources(&self) -> &SourceMap {
		self.original.sources()
	}

	/// Report the failure against the actual originating file. An unlocated
	/// low-level span must never pick up an unrelated caller location.
	#[must_use]
	pub fn diagnostic<E: std::fmt::Display>(
		&self,
		error: &quest_language::vm::RuntimeError<E>,
	) -> quest_language::Diagnostic {
		let Some(span) = error.span.as_deref() else {
			return error.diagnostic(self.sources());
		};
		let Some((owner, source)) = self.original.source_origin(span.source()) else {
			return error.diagnostic(&SourceMap::default());
		};
		let Some(files) = self
			.original
			.files(owner.unwrap_or_else(|| self.original.verified().snapshot()))
		else {
			return error.diagnostic(&SourceMap::default());
		};
		let mut diagnostic = error.diagnostic(&SourceMap::default());
		diagnostic.sources = files.sources().clone();
		diagnostic.occurrence = quest_language::SourceSpan::location(source, span.range()).ok();
		MacroLocation::attach(diagnostic, files.locations())
	}

	#[must_use]
	pub fn locations(&self) -> &[MacroLocation] {
		self.original.locations()
	}
}

#[cfg(test)]
mod tests {
	use super::Invocation;
	use googletest::prelude::*;
	use quest_language::{
		GateKind, SourceMap,
		classical::{FloatWidth, ScalarValue},
		semantic::{CompileLimits, builder::Builder},
		ssa::Captures,
		vm::{GateRequest, InterpreterLimits, QuantumBackend, RunInputs, direct},
	};

	#[derive(Default)]
	struct Observe(Vec<(GateKind, Vec<u64>)>);
	impl QuantumBackend for Observe {
		type Error = std::io::Error;
		fn apply_gate(&mut self, request: GateRequest<'_>) -> std::io::Result<()> {
			if request.targets != [self.0.len() % 2]
				|| request.inverse
				|| !request.controls.is_empty()
			{
				return Err(std::io::Error::other("unexpected operands"));
			}
			self.0.push((
				request.gate,
				request
					.parameters
					.iter()
					.map(|angle| angle.to_bits())
					.collect(),
			));
			Ok(())
		}
		fn measure(&mut self, _: usize) -> std::io::Result<bool> {
			Err(std::io::Error::other("unexpected measurement"))
		}
		fn reset(&mut self, _: usize) -> std::io::Result<()> {
			Err(std::io::Error::other("unexpected reset"))
		}
		fn barrier(&mut self, _: &[usize]) -> std::io::Result<()> {
			Err(std::io::Error::other("unexpected barrier"))
		}
	}

	#[gtest]
	fn unresolved_frontend_keeps_scalar_obligations_until_verification() -> Result<()> {
		use super::{MacroLocation, Template};
		use quest_language::{
			SourceId, SourceSnapshot, Stage, diagnostic::LanguageFailureKind, syntax,
		};
		let source = SourceSnapshot::new(SourceId::new(9), "binding.qasm", "qubit q; rz(0.5) q;");
		let mut tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
		let angle = tokens
			.iter_mut()
			.find(|token| matches!(token.kind, syntax::TokenKind::Number(_)))
			.or_fail()?;
		let span = angle.span.or_fail()?;
		angle.kind = syntax::TokenKind::Capture(0);
		let location = MacroLocation {
			span,
			file: "caller.rs".into(),
			line: 8,
			column: 5,
		};
		let mut sources = SourceMap::default();
		sources.insert(source)?;
		let inline = Template::load(&tokens, SourceMap::default(), vec![location.clone()])?;
		let pending = Template::load(&tokens, sources, vec![location])?;
		let bind = |value: f64| {
			let captures = Captures {
				scalars: [ScalarValue::floating(FloatWidth::F64, value)?].into(),
				..Captures::default()
			};
			pending.bind(&captures, &[])
		};
		let before = bind(-0.0)?;
		let missing = pending.bind(&Captures::default(), &[]).unwrap_err();
		let diagnostic = missing.diagnostic().or_fail()?;
		verify_eq!(diagnostic.stage, Stage::Verification)?;
		verify_eq!(diagnostic.occurrence, Some(span))?;
		verify_true!(matches!(
			diagnostic.cause,
			quest_language::DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::RuntimeCapture,
				..
			}
		))?;
		verify_eq!(diagnostic.labels.first().or_fail()?.span, span)?;
		verify_eq!(diagnostic.sources.slice(span)?, "0.5")?;
		let rust = inline.bind(&Captures::default(), &[]).unwrap_err();
		verify_true!(
			rust.diagnostic()
				.or_fail()?
				.notes
				.iter()
				.any(|note| note.contains("caller.rs:8:5"))
		)?;
		let after = bind(0.25)?;
		drop(pending);
		for (caller, expected) in [(before, -0.0_f64), (after, 0.25)] {
			let entry = caller.verified().runnable().or_fail()?;
			let limits = InterpreterLimits::default();
			let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
			let mut observer = Observe::default();
			verify_eq!(caller.locations().first().or_fail()?.span, span)?;
			verify_true!(caller.sources().get(span.source()).is_some())?;
			let result = direct::run_prepared(
				entry,
				&dispatch,
				&mut observer,
				&RunInputs::default(),
				limits,
			)?;
			verify_eq!(observer.0, [(GateKind::Rz, vec![expected.to_bits()])])?;
			let short = InterpreterLimits {
				steps: result.steps.checked_sub(1).or_fail()?,
				..limits
			};
			let error = direct::run(entry, &mut Observe::default(), &RunInputs::default(), short)
				.unwrap_err();
			verify_eq!(caller.diagnostic(&error).stage, Stage::Execution)?;
		}
		Ok(())
	}

	#[gtest]
	fn source_free_builders_report_alias_errors_directly() -> Result<()> {
		let mut builder = Builder::new()?;
		let q = builder.qubit("q", 1)?;
		builder.gate(GateKind::Cx, &[], &[q.clone(), q])?;
		let result = Invocation::structured(
			builder,
			&Captures::default(),
			SourceMap::default(),
			vec![],
			CompileLimits::default(),
		);
		let Err(crate::LanguageError::Semantic(error)) = result else {
			return fail!("expected a semantic alias error, got {result:?}");
		};
		verify_eq!(error.kind, quest_language::semantic::ErrorKind::Alias)
	}

	#[gtest]
	fn structured_finish_admits_the_worker_input() -> Result<()> {
		let mut builder = Builder::new()?;
		let q = [builder.qubit("q", 1)?];
		for _ in 0..16_385 {
			builder.gate(GateKind::H, &[], &q)?;
		}
		let worker = Invocation::structured(
			builder,
			&Captures::default(),
			SourceMap::default(),
			vec![],
			CompileLimits::default(),
		)?;
		let entry = worker.verified().runnable().or_fail()?;
		let dispatch = direct::prepared::prepare_dispatch(entry, InterpreterLimits::default())?;
		verify_eq!(dispatch.gates().count(), 16_385)
	}

	#[gtest]
	fn structured_finish_keeps_the_checked_bank_and_source_for_both_walks() -> Result<()> {
		let mut builder = Builder::new()?;
		let q = [builder.qubit("q", 2)?];
		let angle = [builder.capture(0)?];
		builder.gate(GateKind::Rx, &angle, &q)?;
		builder.gate(GateKind::Rz, &angle, &q)?;
		let captures = Captures {
			scalars: [ScalarValue::floating(FloatWidth::F64, -0.0)?].into(),
			..Captures::default()
		};
		let bound = Invocation::structured(
			builder,
			&captures,
			SourceMap::default(),
			vec![],
			CompileLimits::default(),
		)?;
		let inputs = RunInputs::default();
		let limits = InterpreterLimits::default();
		verify_eq!(bound.original().scalar_index(0), Some(0))?;
		verify_eq!(bound.original().scalar_index(1), None)?;
		let entry = bound.original().verified().runnable().or_fail()?;
		let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
		let mut direct = Observe::default();
		let output = direct::run(entry, &mut direct, &inputs, limits)?;
		let bits = (-0.0_f64).to_bits();
		verify_eq!(
			direct.0,
			[
				(GateKind::Rx, vec![bits]),
				(GateKind::Rx, vec![bits]),
				(GateKind::Rz, vec![bits]),
				(GateKind::Rz, vec![bits]),
			]
		)?;
		let mut replay = Observe::default();
		let clone = bound.clone();
		let entry = clone.verified().runnable().or_fail()?;
		verify_eq!(
			direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)?,
			output
		)?;
		verify_eq!(replay.0, direct.0)?;
		// A newly verified execution snapshot cannot claim the source dispatch.
		let (source, execution) = clone.into_parts();
		let next = execution
			.program()
			.clone()
			.verify_with_captures(execution.captures().clone(), CompileLimits::default())?;
		let mut repeated = Observe::default();
		let stale = direct::run_prepared(
			next.runnable().or_fail()?,
			&dispatch,
			&mut repeated,
			&inputs,
			limits,
		)
		.unwrap_err();
		verify_true!(matches!(
			stale.cause,
			quest_language::vm::RuntimeCause::InvalidVerifiedProgram(_)
		))?;
		verify_true!(repeated.0.is_empty())?;
		direct::run_prepared(
			source.verified().runnable().or_fail()?,
			&dispatch,
			&mut repeated,
			&inputs,
			limits,
		)?;
		verify_eq!(repeated.0, direct.0)?;
		let exported = quest_language::qasm::export_syntax(
			bound.syntax(),
			quest_language::qasm::ExportLimits::default(),
		);
		verify_true!(exported.is_err())?;
		Ok(())
	}
}

#[cfg(test)]
mod passes;
