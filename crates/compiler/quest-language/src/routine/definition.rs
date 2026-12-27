//! Build the formal slots and linear interface of one coherent definition.
use super::{bytes, check};
use crate::{
	classical::{FloatWidth, ScalarType},
	diagnostic::ResourceKind,
	semantic::{CompileLimits, SemanticError, retained::sum},
	ssa::{
		self, CoherentBody, CoherentInstruction, Interface, LinearId, LinearType, LinearValue,
		PhaseTerm, RoutineId, RoutineProgram, Slot, SlotId, Type, ValueAllocator,
	},
};

pub(super) struct Definition {
	pub program: RoutineProgram,
	pub body: CoherentBody,
	pub values: ValueAllocator,
}

impl Definition {
	pub(super) fn storage(
		width: usize,
		angles: usize,
		instructions: usize,
		phases: usize,
	) -> Result<usize, SemanticError> {
		let slots = sum([width, angles])?;
		let wires = sum([width, 1])?;
		sum([
			size_of::<RoutineProgram>(),
			size_of::<ssa::Routine>(),
			bytes::<Slot<RoutineId>>(slots)?,
			bytes::<SlotId>(slots)?,
			bytes::<LinearValue>(wires)?,
			bytes::<LinearId>(wires)?,
			bytes::<CoherentInstruction>(instructions)?,
			bytes::<PhaseTerm>(phases)?,
		])
	}

	pub(super) fn new(
		width: usize,
		angles: usize,
		instructions: usize,
		phases: usize,
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		check(ResourceKind::CompileBlocks, 1, limits.blocks)?;
		check(ResourceKind::Qubits, width, limits.qubits)?;
		let slots = sum([width, angles])?;
		let wires = sum([width, 1])?;
		let mut program = RoutineProgram::with_capacity(1, 0, slots, limits)?;
		let mut values = program.value_allocator(limits)?;
		let mut body = CoherentBody {
			linear_arguments: Vec::with_capacity(wires),
			linear_outputs: Vec::with_capacity(wires),
			instructions: Vec::with_capacity(instructions),
			phase: Vec::with_capacity(phases),
			bindings: None,
		};
		for index in 0..slots {
			let wire = index >= angles;
			program.slots.push(Slot {
				id: program.slot_id(index),
				region: program.entry,
				name: String::new(),
				ty: if wire {
					Type::Qubit(1)
				} else {
					Type::Scalar(ScalarType::Float(FloatWidth::F64))
				},
				mutable: wire,
				reference: wire,
				interface: Interface::Parameter,
			});
		}
		for index in 0..wires {
			let value = values.allocate_linear(if index == width {
				LinearType::Order
			} else {
				LinearType::Qubit
			})?;
			body.linear_outputs.push(value.id);
			body.linear_arguments.push(value);
		}
		Ok(Self {
			program,
			body,
			values,
		})
	}
}
