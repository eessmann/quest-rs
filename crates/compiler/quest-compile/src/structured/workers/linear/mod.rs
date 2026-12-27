//! Certified worker edits on a verified linear graph.
use super::common::{StructuredWorkerError, budget, lower};
use crate::{
	Error, LanguageError, OptimizerSnapshot, PassClaim, ScopedClaim,
	structured::edit::{Editor, Replacement, StructuredOccurrence, Window},
};
use quest_language::{
	GateKind as G,
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{InstructionKind as K, VerifiedProgram},
};
use quest_math::Limits;
type Result<T> = std::result::Result<T, StructuredWorkerError>;

mod synthesis;
pub(super) use synthesis::synthesize_rotations;
#[cfg(test)]
pub(super) use synthesis::trace_count;
#[cfg(test)]
mod tests;

fn admit(source: &VerifiedProgram) -> Result<(usize, usize)> {
	let bytes = source.retained_bytes().map_err(LanguageError::from)?;
	let instructions = source.blocks().iter().try_fold(0usize, |n, b| {
		n.checked_add(b.instructions.len())
			.ok_or_else(|| budget("worker IR instructions"))
	})?;
	if bytes > 8 * 1024 * 1024 || instructions > 16_384 {
		return Err(budget("worker IR storage"));
	}
	Ok((bytes, instructions))
}
fn editor<'a>(
	source: &'a VerifiedProgram,
	captures: &[ScalarValue],
	(bytes, instructions): (usize, usize),
) -> Result<Editor<'a>> {
	let mut compile = CompileLimits::default();
	// Reserve the pass's plans, owned interfaces and certificates before
	// generation. There are at most 32 requests, 16,384 retained gates and
	// one temporary lowering of at most 8,192 gates on at most four wires.
	let reserve = bytes
		.checked_mul(2)
		.and_then(|n| n.checked_add(32 * 65_536 + (16_384 + 8192) * 512))
		.ok_or(Error::StorageLimit)?;
	compile.storage_bytes = compile
		.storage_bytes
		.checked_sub(reserve)
		.ok_or(Error::StorageLimit)?;
	let mut editor = Editor::new(source, captures, compile, 2_000_000)?;
	editor.work().charge(instructions)?;
	Ok(editor)
}

#[cfg(feature = "workers")]
mod zx;
#[cfg(feature = "workers")]
pub(super) use zx::optimize_zx;
