//! Reusable dispatch recipes derived using the interpreter's own gate resolver.
use super::{
	BTreeMap, Binding, Engine, Fault, Frame, GateBuffer, GateRequest, InstructionKind,
	InterpreterLimits, OwnedGate, QuantumBackend, QuantumKind, Rc, RefCell, RunInputs,
	RuntimeCause, RuntimeError, RuntimeValue, ScalarType, ScalarValue, Sink, ValueId,
	VerifiedProgram, ssa,
};
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Immutable dispatch publication tied to one verified SSA snapshot and capture set.
#[derive(Debug, Clone)]
pub struct PreparedDispatch {
	publication: PublicationId,
	pub(super) snapshot: ssa::SnapshotId,
	pub(super) captures: Vec<ScalarValue>,
	requests: BTreeMap<ValueId, Vec<OwnedGate>>,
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
			.get(&occurrence)
			.map(|requests| self.publication.lanes(occurrence, requests))
	}

	/// Static builtin dispatches in deterministic occurrence/lane order.
	pub fn gates(&self) -> impl Iterator<Item = (DispatchId, GateRequest<'_>)> {
		self.requests
			.iter()
			.flat_map(|(&occurrence, requests)| self.publication.lanes(occurrence, requests))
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

/// Specialize only fully static gates. Potential source traps remain in the VM.
/// The original instructions are never removed, reordered, or evaluated as effects.
/// # Errors
/// Rejects invalid setup, exhausted publication IDs or a publication and
/// capture set that exceed the supplied storage bound.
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
	let mut requests = BTreeMap::new();
	let mut bytes = size_of::<PreparedDispatch>()
		.checked_add(std::mem::size_of_val(captures))
		.filter(|&n| n <= limits.storage_bytes)
		.ok_or_else(|| (*Fault::bare(RuntimeCause::StorageLimit)).finish())?;
	for block in program.blocks() {
		if block.region != program.program().entry {
			continue;
		}
		for instruction in &block.instructions {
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
					{
						let Some(result) = instruction.results.first() else {
							continue;
						};
						let next = bytes
							.checked_add(buffer.bytes)
							.and_then(|n| n.checked_add(size_of::<ValueId>()));
						if let Some(next) = next.filter(|n| *n <= limits.storage_bytes) {
							bytes = next;
							requests.insert(result.id, buffer.requests);
						}
					}
				}
				_ => {}
			}
		}
	}
	Ok(PreparedDispatch {
		publication: PublicationId::fresh()?,
		snapshot: program.snapshot(),
		captures: captures.to_vec(),
		requests,
		bytes,
	})
}
