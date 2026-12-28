//! Versionless records for unresolved templates and original caller sources.
//! The outer artifact owns the stream. Templates own no values or checked IDs.
mod files;
mod finite;
mod syntax;
#[cfg(test)]
pub mod tests;

use super::{
	CompileLimits, SemanticError as Error,
	retained::sum,
	template::{Files, Unresolved},
};
use crate::ssa::storage::{Reader, Writer};
pub use files::{FileOrdinals, FilePool};
use std::sync::Arc;
pub use syntax::{Form, read_syntax, write_syntax};

type Output<'a> = Writer<'a, Vec<u8>>;
type Result<T> = std::result::Result<T, Error>;

pub fn encode(input: &Unresolved, files: &Arc<Files>, limits: CompileLimits) -> Result<Vec<u8>> {
	let mut writer = Writer::buffer(limits, sum([input.retained_bytes, files.retained_bytes()])?)?;
	FileOrdinals::default().write(&mut writer, files)?;
	write_syntax(&mut writer, input.syntax())?;
	Ok(writer.finish())
}

pub fn load(input: &[u8], limits: CompileLimits) -> Result<(Unresolved, Arc<Files>)> {
	let mut reader = Reader::new(input, limits)?;
	let mut pool = FilePool::default();
	let files = pool.read(&mut reader)?;
	let (module, _) = read_syntax(&mut reader, &files, Form::Template)?;
	let live = pool.charge();
	drop(pool);
	let mut remaining = reader.finish()?;
	remaining.storage_bytes = remaining
		.storage_bytes
		.checked_sub(live)
		.ok_or_else(|| Error::budget("template source storage"))?;
	// Already expanded against the pinned registry. Semantic admission rejects
	// any remaining intrinsic definition and derives every obligation anew.
	Ok((Unresolved::admit(module, remaining)?, files))
}
