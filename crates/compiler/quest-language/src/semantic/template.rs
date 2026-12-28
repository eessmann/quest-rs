//! Portable checked frontend templates. Serialized witnesses are never trusted.
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "private admission until compiler artifact integration"
	)
)]
pub(crate) mod storage;
use super::retained::{Heap as _, sum};
use super::{
	CompileLimits, STORAGE_VERSION, SemanticError, TypedModule, incompatible_storage_version,
};
use crate::{SourceId, quantum::RetainedStorage, routine::link::Linked, ssa, syntax};
use std::sync::Arc;

#[doc(hidden)]
pub use super::declarations::{Argument, Requirement, Unresolved};
#[doc(hidden)]
pub use crate::routine::link::{Files, MacroLocation};

/// Structured keys already address the caller's scalar bank. Rust
/// expressions also include routine handles, removed before verification.
#[derive(Debug)]
pub(super) enum ScalarSlots {
	Structured(usize),
	Template(Arc<Vec<super::declarations::ScalarSite>>),
}

/// Fresh linkage of the actual arguments. Keep the declaration and
/// source correspondence with the verified owner.
#[doc(hidden)]
#[derive(Debug)]
pub struct Invocation {
	walk: (usize, usize),
	syntax_bytes: usize,
	syntax: Arc<syntax::Module>,
	scalars: ScalarSlots,
	linked: Linked,
	files: Arc<Files>,
}

// The positional scalar map always comes from the same immutable syntax.
// Retain both until the optimizer drops the last lease for this template.
#[derive(Debug, Clone)]
pub(crate) struct SyntaxStorage {
	syntax: Arc<syntax::Module>,
	sites: Option<Arc<Vec<super::declarations::ScalarSite>>>,
}

impl SyntaxStorage {
	pub(crate) fn identity(&self) -> usize {
		Arc::as_ptr(&self.syntax).addr()
	}
	fn retained_bytes(&self, syntax_bytes: usize) -> Result<usize, SemanticError> {
		let header = size_of::<[usize; 2]>();
		let sites = if let Some(sites) = &self.sites {
			sum([
				header,
				size_of_val(sites.as_ref()),
				sites
					.capacity()
					.checked_mul(size_of::<super::declarations::ScalarSite>())
					.ok_or_else(|| SemanticError::budget("scalar site storage"))?,
			])?
		} else {
			0
		};
		sum([header, syntax_bytes, sites])
	}
}

impl Invocation {
	/// Include source syntax, the original checked publication and its lineage once.
	///
	/// # Errors
	/// Rejects exhausted work or storage during the retained allocation walk.
	#[doc(hidden)]
	pub fn retained_bytes(&self, limits: CompileLimits) -> Result<usize, SemanticError> {
		self.retained_bytes_with(&mut RetainedStorage::default(), limits)
	}

	/// Account for the immutable source on a walk shared with other live owners.
	/// # Errors
	/// Rejects exhausted work or storage while indexing shared allocations.
	#[doc(hidden)]
	pub fn retained_bytes_with(
		&self,
		storage: &mut RetainedStorage,
		limits: CompileLimits,
	) -> Result<usize, SemanticError> {
		let syntax = SyntaxStorage {
			syntax: self.syntax.clone(),
			sites: match &self.scalars {
				ScalarSlots::Structured(_) => None,
				ScalarSlots::Template(sites) => Some(sites.clone()),
			},
		};
		let bytes = syntax.retained_bytes(self.syntax_bytes)?;
		self.linked
			.retained_bytes(storage, limits, syntax, bytes, &self.files)
	}

	/// Bound storage walk visits and identity scratch independently of repeats.
	#[doc(hidden)]
	#[must_use]
	pub const fn storage_walk(&self) -> (usize, usize) {
		self.walk
	}

	/// Move the original builder syntax and its checked definitions together.
	/// # Errors
	/// Rejects invalid use of the actual captures, malformed input or exhausted limits.
	pub fn structured(
		builder: super::builder::Builder,
		captures: &ssa::Captures,
		files: &Arc<Files>,
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		let (syntax, linked) = builder.finish_structured(captures, files.reserved(), limits)?;
		let linked = linked.with_files(Arc::clone(files));
		Ok(Self {
			syntax_bytes: sum([size_of::<syntax::Module>(), syntax.heap()?])?,
			syntax: Arc::new(syntax),
			scalars: ScalarSlots::Structured(captures.scalars.len()),
			walk: linked.storage_walk(),
			linked,
			files: Arc::clone(files),
		})
	}

	#[must_use]
	pub fn sources(&self) -> &crate::SourceMap {
		self.files.sources()
	}

	#[must_use]
	pub fn locations(&self) -> &[MacroLocation] {
		self.files.locations()
	}

	#[must_use]
	pub fn syntax(&self) -> &syntax::Module {
		&self.syntax
	}

	/// Resolve an original caller expression to a scalar in the original bank.
	/// Routine declarations and positions outside this caller have no scalar.
	#[must_use]
	pub fn scalar_index(&self, position: usize) -> Option<usize> {
		match &self.scalars {
			ScalarSlots::Structured(len) => (position < *len).then_some(position),
			ScalarSlots::Template(sites) => sites
				.binary_search_by_key(&position, |site| site.position)
				.ok(),
		}
	}

	/// Imported declarations in source order, including unused entries and aliases.
	#[must_use]
	pub fn declarations(&self) -> &[ssa::RoutineId] {
		self.linked.declarations()
	}

	/// Extract a checked handle with its source and shared import identities.
	/// # Errors
	/// Rejects unknown definitions, program entries and incompatible kinds.
	pub fn routine<K: crate::routine::Kind>(
		&self,
		id: ssa::RoutineId,
	) -> Result<crate::Routine<K>, SemanticError> {
		self.linked.routine(id)
	}

	/// Resolve an emitted span to its original publication and source ID.
	#[must_use]
	pub fn source_origin(&self, source: SourceId) -> Option<(Option<ssa::SnapshotId>, SourceId)> {
		self.linked.source_origin(source)
	}

	#[must_use]
	pub fn files(&self, snapshot: ssa::SnapshotId) -> Option<&Files> {
		self.linked.files(snapshot)
	}

	#[must_use]
	pub const fn verified(&self) -> &ssa::VerifiedRoutineProgram {
		self.linked.verified()
	}
}

impl Unresolved {
	/// Bind the original positional obligations before linkage.
	/// # Errors
	/// Rejects mismatched captures, invalid callers and exhausted limits.
	#[doc(hidden)]
	pub fn invoke(
		&self,
		captures: &ssa::Captures,
		arguments: &[Argument],
		files: &Arc<Files>,
	) -> Result<Invocation, SemanticError> {
		let linked = self.bind(captures, arguments)?.link(files.reserved())?;
		let linked = linked.with_files(Arc::clone(files));
		Ok(Invocation {
			syntax_bytes: self.syntax_bytes,
			syntax: Arc::clone(&self.syntax),
			scalars: ScalarSlots::Template(Arc::clone(&self.scalars)),
			walk: linked.storage_walk(),
			linked,
			files: Arc::clone(files),
		})
	}
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Template<S = syntax::Module, P = ssa::Program> {
	version: u32,
	syntax: S,
	program: P,
}

/// Encode admitted syntax and its checked executable graph at macro expansion.
/// # Errors
/// Rejects encoding failures and the default template storage budget.
pub fn encode(module: &TypedModule) -> Result<String, SemanticError> {
	let template = Template {
		version: STORAGE_VERSION,
		syntax: &module.syntax,
		program: module.program.program(),
	};
	encode_json(&template, CompileLimits::default().storage_bytes)
}

fn encode_json(value: &impl serde::Serialize, limit: usize) -> Result<String, SemanticError> {
	struct Writer {
		bytes: Vec<u8>,
		limit: usize,
		exhausted: bool,
	}
	impl std::io::Write for Writer {
		fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
			let Some(length) = self
				.bytes
				.len()
				.checked_add(bytes.len())
				.filter(|n| *n <= self.limit)
			else {
				self.exhausted = true;
				return Err(std::io::Error::other("template byte limit"));
			};
			if length > self.bytes.capacity() {
				let capacity = self
					.bytes
					.capacity()
					.saturating_mul(2)
					.max(64)
					.max(length)
					.min(self.limit);
				self.bytes
					.try_reserve_exact(capacity.saturating_sub(self.bytes.len()))
					.map_err(|error| {
						self.exhausted = true;
						std::io::Error::other(error)
					})?;
			}
			self.bytes.extend_from_slice(bytes);
			Ok(bytes.len())
		}
		fn flush(&mut self) -> std::io::Result<()> {
			Ok(())
		}
	}
	let mut output = Writer {
		bytes: Vec::new(),
		limit,
		exhausted: false,
	};
	if let Err(error) = serde_json::to_writer(&mut output, value) {
		return Err(if output.exhausted {
			SemanticError::budget("template encoding storage")
		} else {
			SemanticError::invalid(format!("template encoding: {error}"))
		});
	}
	String::from_utf8(output.bytes)
		.map_err(|error| SemanticError::invalid(format!("template encoding: {error}")))
}

/// Materialize an emitted template without parsing or admitting source again.
/// The caller caches this immutable result; captures are bound per invocation.
/// # Errors
/// Rejects malformed encoding, unknown versions, invalid scalar values and IR.
pub fn load(encoded: &str, limits: CompileLimits) -> Result<TypedModule, SemanticError> {
	if encoded.len() > limits.storage_bytes {
		return Err(SemanticError::budget("template encoding storage"));
	}
	let decoded = serde_json::from_str::<Template>(encoded);
	let version = decoded.as_ref().ok().map(|template| template.version);
	if let Some(found) = incompatible_storage_version(encoded, version) {
		return Err(SemanticError::invalid(format!(
			"incompatible circuit template (found version {found}, need version {STORAGE_VERSION}). Please rebuild from source"
		)));
	}
	let template =
		decoded.map_err(|error| SemanticError::invalid(format!("template decoding: {error}")))?;
	// Verification creates a new publication identity. The serialized snapshot
	// does not grant a capability, and no VerifiedProgram is deserializable.
	let program = template.program.verify(limits)?;
	let module = TypedModule {
		syntax: template.syntax,
		program,
	};
	if module.retained_bytes()? > limits.storage_bytes {
		return Err(SemanticError::budget("template retained storage"));
	}
	Ok(module)
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;
	use serde::{Serialize, ser::SerializeSeq};
	use std::cell::Cell;

	struct Counted<'a>(&'a Cell<usize>);
	impl Serialize for Counted<'_> {
		fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
			let mut values = serializer.serialize_seq(Some(100))?;
			for _ in 0..100 {
				self.0.set(self.0.get().saturating_add(1));
				values.serialize_element("escaped \"text\"\n😀")?;
			}
			values.end()
		}
	}
	#[gtest]
	fn template_serialization_stops_at_the_byte_limit() {
		let visited = Cell::new(0);
		let error = encode_json(&Counted(&visited), 32);
		expect_true!(matches!(
			error,
			Err(SemanticError {
				kind: super::super::ErrorKind::Resource,
				..
			})
		));
		expect_true!(visited.get() < 100);
	}
	#[gtest]
	fn template_json_preserves_escaped_values_at_the_exact_limit() -> googletest::Result<()> {
		let value = serde_json::json!({"text":"\"\n😀", "word":u64::MAX});
		let expected = serde_json::to_string(&value)?;
		expect_eq!(encode_json(&value, expected.len())?, expected);
		expect_true!(encode_json(&value, expected.len().saturating_sub(1)).is_err());
		Ok(())
	}
}
