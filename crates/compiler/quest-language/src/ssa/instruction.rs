//! SSA instructions, basic blocks, CFG edges, and terminators.
use super::{
	Access, AccessMode, BlockId, CallArgument, Effect, GateModifier, Place, RegionId, SlotId,
	Value, ValueId,
};
use crate::{
	GateKind, SourceSpan,
	classical::{ScalarType, ScalarValue},
	syntax::{BinaryOperator, UnaryOperator},
};

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
		ty: super::Type,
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
	/// Pure arithmetic can still trap; transformations must preserve those failures.
	#[must_use]
	pub const fn may_trap(&self) -> bool {
		!matches!(self, Self::Constant(_))
	}
	#[must_use]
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
	#[must_use]
	pub fn accesses(&self) -> Vec<Access> {
		let access = |place: &Place, mode| Access {
			place: place.clone(),
			mode,
		};
		match self {
			Self::Load { place, .. } => vec![access(place, AccessMode::Read)],
			Self::Store { place, .. } => vec![access(place, AccessMode::Write)],
			Self::Gate { operands, .. } => operands
				.iter()
				.map(|place| access(place, AccessMode::Quantum))
				.collect(),
			Self::Measure { place, .. } | Self::Reset { place, .. } => {
				vec![access(place, AccessMode::Quantum)]
			}
			Self::Barrier { places, .. } | Self::Payload { places, .. } => places
				.iter()
				.map(|place| access(place, AccessMode::Quantum))
				.collect(),
			Self::Call {
				arguments,
				controls,
				..
			} => arguments
				.iter()
				.filter_map(|argument| match argument {
					CallArgument::Reference { place, mutable } => Some(access(
						place,
						if *mutable {
							AccessMode::Write
						} else {
							AccessMode::Read
						},
					)),
					CallArgument::Value(_) => None,
				})
				.chain(
					controls
						.iter()
						.map(|place| access(place, AccessMode::Quantum)),
				)
				.collect(),
			Self::Input { slot, .. }
			| Self::AllocateArray { slot, .. }
			| Self::Allocate { slot, .. } => vec![Access {
				place: Place {
					slot: *slot,
					indices: Vec::new(),
				},
				mode: AccessMode::Write,
			}],
			_ => Vec::new(),
		}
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
				append_modifiers(&mut values, modifiers);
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
				append_modifiers(&mut values, modifiers);
			}
			_ => {}
		}
		for access in self.accesses() {
			values.extend(access.place.indices);
		}
		values
	}
}
fn append_modifiers(values: &mut Vec<ValueId>, modifiers: &[GateModifier]) {
	values.extend(modifiers.iter().filter_map(|modifier| match modifier {
		GateModifier::Power(value) => Some(*value),
		_ => None,
	}));
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Instruction {
	pub results: Vec<Value>,
	pub kind: InstructionKind,
	pub effect: Effect,
	pub accesses: Vec<Access>,
	pub span: Option<SourceSpan>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Edge {
	pub target: BlockId,
	pub arguments: Vec<ValueId>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Terminator {
	Jump(Edge),
	Branch {
		condition: ValueId,
		then_edge: Edge,
		else_edge: Edge,
	},
	Return {
		value: Option<ValueId>,
		memory: ValueId,
	},
	End {
		memory: ValueId,
	},
}
impl Terminator {
	#[must_use]
	pub fn edges(&self) -> Vec<&Edge> {
		match self {
			Self::Jump(edge) => vec![edge],
			Self::Branch {
				then_edge,
				else_edge,
				..
			} => vec![then_edge, else_edge],
			_ => Vec::new(),
		}
	}
	#[must_use]
	pub fn operands(&self) -> Vec<ValueId> {
		let mut values = self
			.edges()
			.iter()
			.flat_map(|edge| edge.arguments.iter().copied())
			.collect::<Vec<_>>();
		match self {
			Self::Branch { condition, .. } => values.push(*condition),
			Self::Return { value, memory } => {
				values.extend(value);
				values.push(*memory);
			}
			Self::End { memory } => values.push(*memory),
			Self::Jump(_) => {}
		}
		values
	}
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Block {
	pub id: BlockId,
	pub region: RegionId,
	pub arguments: Vec<Value>,
	pub instructions: Vec<Instruction>,
	pub terminator: Option<Terminator>,
	pub predecessors: Vec<BlockId>,
	pub sealed: bool,
}
