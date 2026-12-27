//! Private lowering form consumed by quantum promotion.
use crate::ssa::{
	BlockId, Effect, GateModifier, Place, ProgramId, Region, RegionId, Slot, SlotId, Terminator,
	Value, ValueId,
};
use crate::{
	GateKind, SourceSpan,
	classical::{ScalarType, ScalarValue},
	syntax::{BinaryOperator, UnaryOperator},
};

#[derive(Debug, Clone, PartialEq)]
pub enum InstructionKind {
	Constant(ScalarValue),
	Unary {
		operator: UnaryOperator,
		value: ValueId,
	},
	Binary {
		operator: BinaryOperator,
		left: ValueId,
		right: ValueId,
	},
	Cast {
		value: ValueId,
		ty: ScalarType,
	},
	/// Interpret a real scalar as a gate parameter in radians, separately from source casts.
	GateParameter {
		value: ValueId,
	},
	Array {
		values: Vec<ValueId>,
	},
	Builtin {
		name: String,
		arguments: Vec<ValueId>,
	},
	Index {
		value: ValueId,
		index: ValueId,
	},
	Capture {
		index: usize,
		ty: crate::ssa::Type,
	},
	/// Compute a range successor without overflowing the declared integer width.
	/// Results are the successor (or current value at termination) and a bool.
	RangeAdvance {
		current: ValueId,
		step: ValueId,
		end: ValueId,
	},
	Assert {
		condition: ValueId,
		message: String,
		memory: ValueId,
	},
	Input {
		slot: SlotId,
		memory: ValueId,
	},
	AllocateArray {
		slot: SlotId,
		memory: ValueId,
	},
	Allocate {
		slot: SlotId,
		memory: ValueId,
	},
	Load {
		place: Place,
		memory: ValueId,
	},
	Store {
		place: Place,
		value: ValueId,
		memory: ValueId,
		initializing: bool,
	},
	Call {
		region: RegionId,
		arguments: Vec<CallArgument>,
		controls: Vec<Place>,
		// A finite call already has a checked count. It emits no arithmetic step.
		repeat: crate::ssa::RepeatCount,
		modifiers: Vec<GateModifier>,
		memory: ValueId,
	},
	Gate {
		gate: GateKind,
		arguments: Vec<ValueId>,
		operands: Vec<Place>,
		modifiers: Vec<GateModifier>,
		memory: ValueId,
	},
	Measure {
		place: Place,
		memory: ValueId,
	},
	/// Irreversible quantum effect backed by an immutable checked payload bank.
	Payload {
		capture: usize,
		places: Vec<Place>,
		memory: ValueId,
	},
	Reset {
		place: Place,
		memory: ValueId,
	},
	Barrier {
		places: Vec<Place>,
		memory: ValueId,
	},
}
impl InstructionKind {
	pub const fn memory(&self) -> Option<ValueId> {
		match self {
			Self::Assert { memory, .. }
			| Self::Input { memory, .. }
			| Self::AllocateArray { memory, .. }
			| Self::Allocate { memory, .. }
			| Self::Load { memory, .. }
			| Self::Store { memory, .. }
			| Self::Call { memory, .. }
			| Self::Gate { memory, .. }
			| Self::Measure { memory, .. }
			| Self::Reset { memory, .. }
			| Self::Payload { memory, .. }
			| Self::Barrier { memory, .. } => Some(*memory),
			_ => None,
		}
	}
	#[must_use]
	pub const fn effect(&self) -> Effect {
		match self {
			Self::Load { .. } => Effect::Read,
			Self::Input { .. }
			| Self::AllocateArray { .. }
			| Self::Allocate { .. }
			| Self::Store { .. } => Effect::Write,
			Self::Gate { .. }
			| Self::Payload { .. }
			| Self::Reset { .. }
			| Self::Barrier { .. } => Effect::Quantum,
			Self::Measure { .. } | Self::Assert { .. } => Effect::Observe,
			Self::Call { .. } => Effect::Call,
			_ => Effect::Pure,
		}
	}
	pub fn places(&self) -> impl Iterator<Item = &Place> {
		let (arguments, places): (&[CallArgument], &[Place]) = match self {
			Self::Load { place, .. }
			| Self::Store { place, .. }
			| Self::Measure { place, .. }
			| Self::Reset { place, .. } => (&[], std::slice::from_ref(place)),
			Self::Gate { operands, .. } => (&[], operands),
			Self::Barrier { places, .. } | Self::Payload { places, .. } => (&[], places),
			Self::Call {
				arguments,
				controls,
				..
			} => (arguments, controls),
			_ => (&[], &[]),
		};
		arguments
			.iter()
			.filter_map(|arg| match arg {
				CallArgument::Reference { place, .. } => Some(place),
				CallArgument::Value(_) => None,
			})
			.chain(places)
	}
	#[must_use]
	pub fn operands(&self) -> Vec<ValueId> {
		let mut values = self.memory().into_iter().collect::<Vec<_>>();
		match self {
			Self::Assert { condition, .. } => values.push(*condition),
			Self::RangeAdvance { current, step, end } => values.extend([*current, *step, *end]),
			Self::Unary { value, .. }
			| Self::Cast { value, .. }
			| Self::GateParameter { value }
			| Self::Store { value, .. } => {
				values.push(*value);
			}
			Self::Binary { left, right, .. } => values.extend([*left, *right]),
			Self::Array { values: items }
			| Self::Builtin {
				arguments: items, ..
			} => values.extend(items),
			Self::Index { value, index } => values.extend([*value, *index]),
			Self::Gate {
				arguments,
				modifiers,
				..
			} => {
				values.extend(arguments);
				values.extend(modifier_values(modifiers));
			}
			Self::Call {
				arguments,
				modifiers,
				..
			} => {
				values.extend(arguments.iter().filter_map(|argument| match argument {
					CallArgument::Value(id) => Some(*id),
					CallArgument::Reference { .. } => None,
				}));
				values.extend(modifier_values(modifiers));
			}
			_ => {}
		}
		for place in self.places() {
			values.extend(&place.indices);
		}
		values
	}
}
fn modifier_values(modifiers: &[GateModifier]) -> impl Iterator<Item = ValueId> + '_ {
	modifiers.iter().filter_map(|modifier| match modifier {
		GateModifier::Power(value) => Some(*value),
		_ => None,
	})
}
#[derive(Debug, Clone, PartialEq)]
pub struct Instruction {
	pub results: Vec<Value>,
	pub kind: InstructionKind,
	pub span: Option<SourceSpan>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
	pub id: BlockId,
	pub region: RegionId,
	pub arguments: Vec<Value>,
	pub instructions: Vec<Instruction>,
	pub terminator: Option<Terminator>,
	pub predecessors: Vec<BlockId>,
	pub sealed: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallArgument {
	Value(ValueId),
	Reference { place: Place, mutable: bool },
}
/// Mutable candidate representation. No executor should accept it directly.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
	pub id: ProgramId,
	pub entry: RegionId,
	pub regions: Vec<Region>,
	pub blocks: Vec<Block>,
	pub slots: Vec<Slot>,
}
