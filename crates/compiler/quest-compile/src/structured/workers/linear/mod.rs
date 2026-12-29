//! Certified worker edits on a verified linear graph.
use super::common::{StructuredWorkerError, budget, lower};
use crate::{
	Error, LanguageError, OptimizerSnapshot, PassClaim, ScopedClaim,
	structured::edit::{Editor, Graph, Replacement, StructuredOccurrence, Window},
};
use quest_language::{
	GateKind as G,
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{InstructionKind as K, VerifiedProgram},
};
use quest_math::Limits;
type Result<T> = std::result::Result<T, StructuredWorkerError>;

pub(super) mod counts;
mod synthesis;
pub(super) use synthesis::synthesize_rotations;
#[cfg(test)]
pub(super) use synthesis::trace_count;
#[cfg(test)]
mod tests;

pub(super) fn admit(source: &impl Graph) -> Result<(usize, usize)> {
	let bytes = source.table_bytes()?;
	let mut instructions = source.blocks().iter().try_fold(0usize, |n, b| {
		n.checked_add(b.instructions.len())
			.ok_or_else(|| budget("worker IR instructions"))
	})?;
	for routine in source.routines() {
		if let quest_language::ssa::RoutineBody::Coherent(body) = &routine.body {
			instructions = instructions
				.checked_add(body.instructions.len())
				.and_then(|n| n.checked_add(body.phase.len()))
				.ok_or_else(|| budget("worker IR instructions"))?;
		}
	}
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
	let compile = reserve(CompileLimits::default(), bytes)?;
	let mut editor = Editor::new(source, captures, compile, 2_000_000)?;
	editor.work().charge(instructions)?;
	Ok(editor)
}

pub(super) fn reserve(mut compile: CompileLimits, bytes: usize) -> Result<CompileLimits> {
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
	Ok(compile)
}

#[cfg(feature = "workers")]
mod zx;
#[cfg(feature = "workers")]
pub(super) use zx::optimize_zx;
