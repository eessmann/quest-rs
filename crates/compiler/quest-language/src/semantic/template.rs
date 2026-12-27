//! Portable checked frontend templates. Serialized witnesses are never trusted.
use super::{
	CompileLimits, STORAGE_VERSION, SemanticError, TypedModule, incompatible_storage_version,
};
use crate::{SourceId, routine::link::Linked, ssa, syntax};

#[doc(hidden)]
pub use super::declarations::{Argument, Requirement, Unresolved};

/// Fresh linkage of the actual arguments. Keep the declaration and
/// source correspondence with the verified owner.
#[doc(hidden)]
pub struct Invocation(Linked);

impl Invocation {
	#[must_use]
	pub const fn verified(&self) -> &ssa::VerifiedRoutineProgram {
		self.0.verified()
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
		sources: &[SourceId],
	) -> Result<Invocation, SemanticError> {
		self.bind(captures, arguments)?
			.link(sources)
			.map(Invocation)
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
