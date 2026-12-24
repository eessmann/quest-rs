//! Reusable dispatch recipes derived using the interpreter's own gate resolver.
use super::{
	Binding, Engine, Fault, Frame, GateBuffer, GateRequest, InterpreterLimits, OwnedGate,
	QuantumBackend, QuantumKind, RunInputs, RuntimeCause, RuntimeError, RuntimeValue, Sink,
};
use crate::{
	classical::{ScalarType, ScalarValue},
	ssa::{self, InstructionKind, ValueId, VerifiedProgram},
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{cell::RefCell, rc::Rc};

/// Process-local identity of one static gate lane.
///
/// Each [`prepare_dispatch`] call issues fresh IDs even for identical inputs.
/// Clones and repeated runs preserve them. Keep IDs out of persisted data
/// and agreement between ranks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DispatchId {
	publication: PublicationId,
	occurrence: usize,
	lane: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct PublicationId(u64);

impl PublicationId {
	fn fresh() -> Result<Self, RuntimeError<std::convert::Infallible>> {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
			.map(Self)
			.map_err(|_| (*Fault::bare(RuntimeCause::DispatchIdExhausted)).finish())
	}

	fn lanes(
		self,
		occurrence: ValueId,
		requests: &[OwnedGate],
	) -> impl ExactSizeIterator<Item = (DispatchId, &OwnedGate)> {
		// Verification ensures every value in this publication has the same SSA owner.
		requests.iter().enumerate().map(move |(lane, request)| {
			let id = DispatchId {
				publication: self,
				occurrence: occurrence.index(),
				lane,
			};
			(id, request)
		})
	}
}

type Occurrence = (ValueId, Vec<OwnedGate>);

/// Immutable dispatch publication tied to one verified SSA snapshot and capture set.
#[derive(Debug, Clone)]
pub struct PreparedDispatch {
	publication: PublicationId,
	pub(super) snapshot: ssa::SnapshotId,
	captures: Box<[ScalarValue]>,
	requests: Vec<Occurrence>,
	bytes: usize,
}
impl PreparedDispatch {
	pub(super) fn captures_match(&self, other: &[ScalarValue]) -> bool {
		self.captures.len() == other.len()
			&& self.captures.iter().zip(other).all(|(a, b)| {
				a.ty() == b.ty()
					&& match a.ty() {
						ScalarType::Float(_) => {
							a.to_f64().map(f64::to_bits) == b.to_f64().map(f64::to_bits)
						}
						_ => a == b,
					}
			})
	}

	pub(super) fn requests_for(
		&self,
		occurrence: ValueId,
	) -> Option<impl ExactSizeIterator<Item = (DispatchId, &OwnedGate)>> {
		self.requests
			.binary_search_by_key(&occurrence, |(id, _)| *id)
			.ok()
			.and_then(|index| self.requests.get(index))
			.map(|(_, requests)| self.publication.lanes(occurrence, requests))
	}

	/// Static builtin dispatches in deterministic occurrence/lane order.
	pub fn gates(&self) -> impl Iterator<Item = (DispatchId, GateRequest<'_>)> {
		self.requests
			.iter()
			.flat_map(|(occurrence, requests)| self.publication.lanes(*occurrence, requests))
			.filter_map(|(id, request)| {
				let QuantumKind::Builtin(gate) = request.kind else {
					return None;
				};
				Some((
					id,
					GateRequest {
						gate,
						parameters: &request.parameters,
						targets: &request.targets,
						controls: &request.controls,
						inverse: request.inverse,
					},
				))
			})
	}
	#[must_use]
	pub const fn occurrences(&self) -> usize {
		self.requests.len()
	}
	/// Storage charged for the publication, captures and retained gate requests.
	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.bytes
	}
}
#[derive(Default)]
struct NoBackend;
impl QuantumBackend for NoBackend {
	type Error = std::convert::Infallible;
	fn apply_gate(&mut self, _: GateRequest<'_>) -> Result<(), Self::Error> {
		Ok(())
	}
	fn measure(&mut self, _: usize) -> Result<bool, Self::Error> {
		Ok(false)
	}
	fn reset(&mut self, _: usize) -> Result<(), Self::Error> {
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> Result<(), Self::Error> {
		Ok(())
	}
}

impl GateBuffer {
	// Dispatch has already charged each occupied slot and its operand capacities.
	fn with_spare_capacity(&self, used: usize) -> Option<usize> {
		self.requests
			.capacity()
			.checked_sub(self.requests.len())?
			.checked_mul(size_of::<OwnedGate>())?
			.checked_add(used)
	}
}

impl Engine<'_, NoBackend> {
	// The frame, publication and request index are live together during specialization.
	fn reserve_occurrences(
		&mut self,
		candidates: usize,
	) -> Result<Vec<Occurrence>, RuntimeError<std::convert::Infallible>> {
		let storage_limit = || (*Fault::bare(RuntimeCause::StorageLimit)).finish();
		let base = self
			.storage_used
			.checked_add(size_of::<PreparedDispatch>())
			.and_then(|n| n.checked_add(std::mem::size_of_val(self.captures)))
			.filter(|&n| n <= self.limits.storage_bytes)
			.ok_or_else(storage_limit)?;
		let capacity = self
			.limits
			.storage_bytes
			.saturating_sub(base)
			.checked_div(size_of::<Occurrence>())
			.ok_or_else(storage_limit)?;
		let mut requests = Vec::new();
		requests
			.try_reserve_exact(candidates.min(capacity))
			.map_err(|_| (*Fault::bare(RuntimeCause::Allocation)).finish())?;
		self.storage_used = requests
			.capacity()
			.checked_mul(size_of::<Occurrence>())
			.and_then(|n| base.checked_add(n))
			.filter(|&n| n <= self.limits.storage_bytes)
			.ok_or_else(storage_limit)?;
		Ok(requests)
	}
}

/// Specialize only fully static gates. Potential source traps remain in the VM.
/// The original instructions are never removed, reordered, or evaluated as effects.
/// # Errors
/// Rejects invalid setup, exhausted publication IDs or insufficient storage
/// for the VM frame, publication and captures. Gates that do not fit stay dynamic.
pub fn prepare_dispatch(
	program: &VerifiedProgram,
	captures: &[ScalarValue],
	limits: InterpreterLimits,
) -> Result<PreparedDispatch, RuntimeError<std::convert::Infallible>> {
	let mut backend = NoBackend;
	let inputs = RunInputs::default();
	let mut engine =
		Engine::new(program, &mut backend, &inputs, captures, limits).map_err(|f| (*f).finish())?;
	let mut frame = Frame {
		region: program.program().entry,
		slots: vec![None; program.slots().len()],
		values: vec![None; engine.value_capacity],
	};
	for (slot, qubits) in &engine.qubit_offsets {
		let target = frame.slots.get_mut(slot.index()).ok_or_else(|| {
			(*Fault::bare(RuntimeCause::InvalidVerifiedProgram(
				"prepared slot identity",
			)))
			.finish()
		})?;
		*target = Some(Binding::Owned(Rc::new(RefCell::new(Some(
			RuntimeValue::Qubits(qubits.clone()),
		)))));
	}
	let scratch = engine.storage_used;
	let instructions = program
		.blocks()
		.iter()
		.filter(|block| block.region == program.program().entry)
		.flat_map(|block| &block.instructions);
	// Reserve a bounded, contiguous occurrence index, including empty request lists.
	let candidates = instructions
		.clone()
		.filter(|instruction| matches!(instruction.kind, InstructionKind::Gate { .. }))
		.count();
	let mut requests = engine.reserve_occurrences(candidates)?;
	for instruction in instructions {
		match &instruction.kind {
			InstructionKind::Constant(_)
			| InstructionKind::Unary { .. }
			| InstructionKind::Binary { .. }
			| InstructionKind::Cast { .. }
			| InstructionKind::GateParameter { .. }
			| InstructionKind::Capture { .. }
			| InstructionKind::Builtin { .. } => {
				// Failure here is retained source behavior, never a preparation failure.
				let _ = engine.execute_instruction(&mut frame, instruction, &mut Sink::Backend);
			}
			InstructionKind::Gate {
				gate,
				arguments,
				operands,
				modifiers,
				..
			} => {
				if requests.len() == requests.capacity() {
					break;
				}
				let Some(result) = instruction.results.first() else {
					continue;
				};
				let before = engine.storage_used;
				let mut buffer = GateBuffer::default();
				if engine
					.execute_gate(
						&frame,
						*gate,
						arguments,
						operands,
						modifiers,
						&mut Sink::Buffer(&mut buffer),
					)
					.is_ok()
					&& let Some(used) = buffer
						.with_spare_capacity(engine.storage_used)
						.filter(|&n| n <= limits.storage_bytes)
				{
					engine.storage_used = used;
					requests.push((result.id, buffer.requests));
				} else {
					// A failed specialization drops any lanes it already buffered.
					engine.storage_used = before;
				}
			}
			_ => {}
		}
	}
	requests.sort_unstable_by_key(|(id, _)| *id);
	Ok(PreparedDispatch {
		publication: PublicationId::fresh()?,
		snapshot: program.snapshot(),
		captures: captures.into(),
		requests,
		bytes: engine
			.storage_used
			.checked_sub(scratch)
			.ok_or_else(|| (*Fault::bare(RuntimeCause::StorageLimit)).finish())?,
	})
}
