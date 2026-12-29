//! Specialization follows the same physical positions as execution. A
//! speculative failure leaves that instruction dynamic. No effect runs.
use super::super::{
	GateBuffer, InterpreterLimits, PreparedDispatch, RunInputs, RuntimeError, Sink,
	prepared::{NoBackend, PublicationId, reserve_occurrences},
};
use super::{Engine, K, VerifiedProgram, registers::Registers, storage::classical_frame};
use crate::classical::ScalarValue;
use std::convert::Infallible;

/// Prepare fully static entry-region gates without executing source effects.
/// # Errors
/// Rejects invalid setup, exhaustion of publication IDs or insufficient
/// storage for the frame, publication and captures.
pub fn prepare_dispatch(
	program: &VerifiedProgram,
	captures: &[ScalarValue],
	limits: InterpreterLimits,
) -> Result<PreparedDispatch, RuntimeError<Infallible>> {
	let mut backend = NoBackend;
	let inputs = RunInputs::default();
	let mut engine = Engine::new(program, &mut backend, &inputs, captures, limits)
		.map_err(|error| (*error).finish())?;
	let scratch = engine.storage_used;
	let blocks = program
		.blocks()
		.iter()
		.filter(|block| block.region == program.program().entry);
	let candidates = blocks
		.clone()
		.flat_map(|block| &block.instructions)
		.filter(|item| matches!(item.kind, K::Gate { .. }))
		.count();
	let (mut requests, used) =
		reserve_occurrences(scratch, captures, limits.storage_bytes, candidates)?;
	engine.storage_used = used;
	let mut frame = classical_frame(program).map_err(RuntimeError::bare)?;
	for block in blocks {
		if requests.len() == requests.capacity() {
			break;
		}
		let mut registers = Registers::new(block);
		// Every incoming whole register preserves its slot, regardless of
		// which edge was taken. No loop interpretation is necessary here.
		let positions = engine.allocation.iter().filter(|w| w.width > 0);
		for (arg, &wires) in block
			.linear_arguments
			.iter()
			.filter(|arg| !matches!(arg.ty, crate::ssa::LinearType::Order))
			.zip(positions)
		{
			let _ = registers.set::<Infallible>(arg.id, wires);
		}
		for (index, item) in block.instructions.iter().enumerate() {
			match &item.kind {
				K::Constant(_)
				| K::Unary { .. }
				| K::Binary { .. }
				| K::Cast { .. }
				| K::GateParameter { .. }
				| K::Capture { .. }
				| K::Builtin { .. } => {
					let _ = engine.classical(&mut frame, item);
				}
				K::CheckedTake { checks } => {
					// The held prefix stays known even when a selection is
					// dynamic. A later put can therefore recover the whole.
					if let Some(operation) = item
						.linear_results
						.get(item.linear_operands.len())
						.and_then(|first| registers.consumer(first.id))
						.and_then(|i| block.instructions.get(i))
					{
						let _ = engine.check(&frame, &mut registers, item, operation, checks);
					}
				}
				K::Gate { .. } => {
					if requests.len() == requests.capacity() {
						break;
					}
					let before = engine.storage_used;
					let steps = engine.steps;
					let mut buffer = GateBuffer::default();
					if engine
						.gate(&frame, &registers, item, &mut Sink::Buffer(&mut buffer))
						.is_ok()
					{
						requests.push(((block.id, index), buffer.requests));
					} else {
						engine.storage_used = before;
						engine.steps = steps;
					}
					let _ = engine.transport(item, &mut registers);
				}
				_ => {
					let _ = engine.transport(item, &mut registers);
				}
			}
		}
	}
	Ok(PreparedDispatch {
		publication: PublicationId::fresh()?,
		snapshot: program.snapshot(),
		captures: captures.into(),
		requests,
		bytes: engine.storage_used.saturating_sub(scratch),
	})
}
