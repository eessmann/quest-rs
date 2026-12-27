//! One immutable template per macro site, one linked owner per evaluation.
use crate::{Angle, AngleCapture, LanguageError, MacroLocation, capture_angle};
use quest_language::{
	Routine, SourceId, SourceMap, Unitary,
	classical::ScalarValue,
	routine::Coherent,
	semantic::{
		CompileLimits,
		template::{self, Argument, Unresolved},
	},
	ssa::{Captures, VerifiedRoutineProgram},
	syntax,
};
use std::collections::BTreeMap;

pub struct Template {
	input: Unresolved,
	sources: SourceMap,
	locations: Vec<MacroLocation>,
	reserved: Box<[SourceId]>,
}

pub struct Invocation {
	template: &'static Template,
	bound: template::Invocation,
}

/// Accumulate scalar and handle captures in separate namespaces while
/// executing each Rust expression once, in lexical order.
pub struct Arguments {
	scalars: Vec<ScalarValue>,
	exact: BTreeMap<usize, Angle>,
	handles: Vec<Argument>,
}

impl Arguments {
	/// # Errors
	/// Rejects unrepresentable or exhausted capture storage.
	pub fn new(scalars: usize, handles: usize) -> Result<Self, LanguageError> {
		let mut values = Vec::new();
		let mut routines = Vec::new();
		values
			.try_reserve_exact(scalars)
			.map_err(|_| LanguageError::Budget("scalar captures"))?;
		routines
			.try_reserve_exact(handles)
			.map_err(|_| LanguageError::Budget("routine captures"))?;
		Ok(Self {
			scalars: values,
			exact: BTreeMap::new(),
			handles: routines,
		})
	}

	/// # Errors
	/// Rejects nonfinite or unbound angles.
	pub fn angle(&mut self, angle: impl AngleCapture) -> Result<(), LanguageError> {
		let value = capture_angle(angle)?;
		if let Some(exact) = value.exact() {
			self.exact.insert(self.scalars.len(), exact.clone());
		}
		self.scalars.push(value.scalar());
		Ok(())
	}

	pub fn coherent<K: Coherent>(&mut self, position: usize, handle: Routine<K>) {
		self.handles.push(Argument::routine(position, handle));
	}

	pub fn unitary(&mut self, position: usize, handle: Routine<Unitary>) {
		self.handles.push(Argument::unitary(position, handle));
	}
}

impl Template {
	/// # Errors
	/// Rejects malformed or oversized source before caching the unresolved draft.
	pub fn load(
		tokens: &[syntax::Token],
		sources: SourceMap,
		locations: Vec<MacroLocation>,
	) -> Result<Self, LanguageError> {
		let syntax = syntax::parse_tokens(tokens, syntax::ParseLimits::default())?;
		let input =
			quest_language::qasm::admit_template(syntax, &sources, CompileLimits::default())?;
		let ids = sources
			.iter()
			.map(quest_language::SourceSnapshot::id)
			.chain(locations.iter().map(|loc| loc.span.source()));
		let mut reserved = Vec::new();
		reserved
			.try_reserve_exact(ids.size_hint().0)
			.map_err(|_| LanguageError::Budget("source identities"))?;
		reserved.extend(ids);
		reserved.sort_unstable();
		reserved.dedup();
		Ok(Self {
			input,
			sources,
			locations,
			reserved: reserved.into_boxed_slice(),
		})
	}

	/// # Errors
	/// Rejects mismatched actuals and failed verification of this invocation.
	pub fn invoke(&'static self, arguments: Arguments) -> Result<Invocation, LanguageError> {
		let captures = Captures {
			scalars: arguments.scalars.into(),
			exact: arguments.exact.into(),
			..Captures::default()
		};
		let bound = self
			.input
			.invoke(&captures, &arguments.handles, &self.reserved)
			.map_err(|error| {
				let diagnostic = error
					.into_diagnostic(quest_language::Stage::Verification, self.sources.clone());
				LanguageError::Diagnostic(Box::new(MacroLocation::attach(
					diagnostic,
					&self.locations,
				)))
			})?;
		Ok(Invocation {
			template: self,
			bound,
		})
	}
}

impl Invocation {
	#[must_use]
	pub const fn verified(&self) -> &VerifiedRoutineProgram {
		self.bound.verified()
	}

	#[must_use]
	pub const fn syntax(&self) -> &syntax::Module {
		self.template.input.syntax()
	}

	#[must_use]
	pub const fn sources(&self) -> &SourceMap {
		&self.template.sources
	}

	#[must_use]
	pub fn locations(&self) -> &[MacroLocation] {
		&self.template.locations
	}
}
