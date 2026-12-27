//! Instructions carry their quantum dependencies as input and output values.
use super::{BlockId, LinearId, LinearValue};
use crate::{
	GateKind, SourceSpan,
	classical::{ScalarType, ScalarValue},
	ssa::{
		Access, AccessMode, Effect, GateModifier, Place, RegionId, SlotId, Type, Value, ValueId,
	},
	syntax::{BinaryOperator, UnaryOperator},
};

/// One step in the bounds phase of a checked take.
///
/// Preserve operand order across input registers. Check distinctness only
/// after all bounds pass, even for zero repetitions. Builtins check powers
/// before selections. Calls resolve arguments in signature order, check
/// powers, then resolve external controls. Powers and classical references
/// must match the operation that consumes the selected values.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Check {
	/// Index into the take's linear operands, then evaluate the full path.
	/// An empty path selects the whole input. Indices after the first
	/// select from width one.
	Selection {
		register: usize,
		indices: Vec<ValueId>,
	},
	/// Accumulate a power at the same point as in the source operation,
	/// preserving modifier overflow relative to index failures.
	Power(ValueId),
	/// Resolve this classical reference's bounds in signature order. Only
	/// the call reads or writes the underlying storage.
	Reference(Place),
}

/// One argument per formal parameter, in signature order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CallArgument {
	Value(ValueId),
	Reference {
		place: Place,
		mutable: bool,
	},
	/// Consume the next linear operand. Only a qubit or a whole register
	/// can enter a callee.
	Quantum,
}

/// A transition between two order tokens. These are linear IDs, but this
/// dependency never contributes to depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Order {
	pub input: LinearId,
	pub output: LinearId,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum InstructionKind<R = RegionId, M = Vec<GateModifier>> {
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
		ty: Type,
	},
	/// Return the successor (current at termination) and whether to continue.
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
	/// Define one whole value for the owned slot.
	Allocate {
		slot: SlotId,
	},
	/// Take a group of distinct known elements from one whole register.
	/// Results are the remaining register, then the qubits in index-list order.
	Take {
		indices: Vec<usize>,
	},
	/// Consume that register and the current versions of its qubits, in
	/// take order, and yield one whole register. No index is evaluated.
	Put,
	/// Check one operation's run-time operands together. Consume distinct
	/// whole inputs. Yield one held remainder per input in input order,
	/// followed by the selected values in selection order. The remainders
	/// stay in the caller, even when the checked operation is a call.
	/// Each selection corresponds to one operand of that operation, in
	/// operand order, including any known elements of a checked register.
	CheckedTake {
		checks: Vec<Check>,
	},
	/// Consume the held prefix followed by the updated selections, both
	/// in checked-take result order. Produce the whole inputs in their
	/// original order. The result count is the length of the held prefix.
	PutHeld,
	/// The linear tuple lists quantum arguments in signature order followed
	/// by explicit controls. Results preserve those positions. Only calls
	/// with classical storage effects need a memory input and result.
	Call {
		region: R,
		arguments: Vec<CallArgument>,
		modifiers: M,
		memory: Option<ValueId>,
	},
	/// One qubit or whole register, plus one classical bit result per lane
	/// packed into a single classical value.
	Measure,
	/// One qubit or whole register.
	Reset,
	/// Ordered scalar qubits for a numerical matrix or channel.
	Payload {
		capture: usize,
	},
	/// A bare barrier consumes every live whole input, but passes an empty
	/// wire list to the backend. An explicit barrier lists its operands.
	Barrier {
		all: bool,
	},
	/// Explicit controls, intrinsic controls, then targets. Each input has
	/// a result in the same position. Whole registers broadcast over lanes.
	/// An uncontrolled global phase has no linear operands or results.
	Gate {
		gate: GateKind,
		arguments: Vec<ValueId>,
		modifiers: Vec<GateModifier>,
	},
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Instruction<R = RegionId, M = Vec<GateModifier>> {
	pub kind: InstructionKind<R, M>,
	pub results: Vec<Value>,
	pub linear_operands: Vec<LinearId>,
	pub linear_results: Vec<LinearValue>,
	/// Separate from the quantum tuple, including on classical failures.
	pub order: Option<Order>,
	pub span: Option<SourceSpan>,
}

impl<R, M> Instruction<R, M> {
	/// Split a call into its quantum arguments and external controls.
	/// Returns none for other operations or an incomplete argument prefix.
	#[must_use]
	pub fn call_operands(&self) -> Option<(&[LinearId], &[LinearId])> {
		let InstructionKind::Call { arguments, .. } = &self.kind else {
			return None;
		};
		let count = arguments
			.iter()
			.filter(|arg| matches!(arg, CallArgument::Quantum))
			.count();
		self.linear_operands.split_at_checked(count)
	}

	pub fn linear_uses(&self) -> impl Iterator<Item = LinearId> + '_ {
		self.linear_operands
			.iter()
			.copied()
			.chain(self.order.map(|order| order.input))
	}

	pub fn linear_definitions(&self) -> impl Iterator<Item = LinearId> + '_ {
		self.linear_results
			.iter()
			.map(|result| result.id)
			.chain(self.order.map(|order| order.output))
	}
}

fn powers(modifiers: &[GateModifier]) -> impl Iterator<Item = ValueId> + '_ {
	modifiers.iter().filter_map(|modifier| match modifier {
		GateModifier::Power(value) => Some(*value),
		_ => None,
	})
}

impl InstructionKind {
	/// All classical uses, preserving repeated references.
	#[must_use]
	pub fn operands(&self) -> Vec<ValueId> {
		self.operands_with(|modifiers| powers(modifiers))
	}
}

impl InstructionKind<super::RoutineId, super::CallModifiers> {
	/// All classical uses. The fixed repeat count reads no classical value.
	#[must_use]
	pub fn classical_operands(&self) -> Vec<ValueId> {
		self.operands_with(|_| std::iter::empty())
	}
}

impl<R, M> InstructionKind<R, M> {
	#[must_use]
	pub const fn memory(&self) -> Option<ValueId> {
		match self {
			Self::Assert { memory, .. }
			| Self::Input { memory, .. }
			| Self::AllocateArray { memory, .. }
			| Self::Load { memory, .. }
			| Self::Store { memory, .. } => Some(*memory),
			Self::Call { memory, .. } => *memory,
			_ => None,
		}
	}

	/// The effect category alone says nothing about classical failures.
	#[must_use]
	pub const fn effect(&self) -> Effect {
		match self {
			Self::Load { .. } => Effect::Read,
			Self::Input { .. } | Self::AllocateArray { .. } | Self::Store { .. } => Effect::Write,
			Self::Assert { .. } | Self::Measure => Effect::Observe,
			Self::Allocate { .. }
			| Self::Take { .. }
			| Self::Put
			| Self::CheckedTake { .. }
			| Self::PutHeld
			| Self::Gate { .. }
			| Self::Payload { .. }
			| Self::Barrier { .. }
			| Self::Reset => Effect::Quantum,
			Self::Call { .. } => Effect::Call,
			Self::Constant(_)
			| Self::Unary { .. }
			| Self::Binary { .. }
			| Self::Cast { .. }
			| Self::GateParameter { .. }
			| Self::Array { .. }
			| Self::Builtin { .. }
			| Self::Index { .. }
			| Self::Capture { .. }
			| Self::RangeAdvance { .. } => Effect::Pure,
		}
	}

	/// Classical storage accessed by this operation.
	#[must_use]
	pub fn accesses(&self) -> Vec<Access> {
		match self {
			Self::Input { slot, .. } | Self::AllocateArray { slot, .. } => vec![Access {
				place: Place {
					slot: *slot,
					indices: Vec::new(),
				},
				mode: AccessMode::Write,
			}],
			Self::Load { place, .. } => vec![Access {
				place: place.clone(),
				mode: AccessMode::Read,
			}],
			Self::Store { place, .. } => vec![Access {
				place: place.clone(),
				mode: AccessMode::Write,
			}],
			Self::Call { arguments, .. } => arguments
				.iter()
				.filter_map(|argument| {
					let CallArgument::Reference { place, mutable } = argument else {
						return None;
					};
					Some(Access {
						place: place.clone(),
						mode: if *mutable {
							AccessMode::Write
						} else {
							AccessMode::Read
						},
					})
				})
				.collect(),
			_ => Vec::new(),
		}
	}

	fn operands_with<'a, I: Iterator<Item = ValueId>>(
		&'a self,
		call_powers: impl FnOnce(&'a M) -> I,
	) -> Vec<ValueId> {
		let mut values = self.memory().into_iter().collect::<Vec<_>>();
		match self {
			Self::Unary { value, .. }
			| Self::Cast { value, .. }
			| Self::GateParameter { value } => values.push(*value),
			Self::Binary { left, right, .. } => values.extend([*left, *right]),
			Self::Array { values: items }
			| Self::Builtin {
				arguments: items, ..
			} => values.extend(items),
			Self::Index { value, index } => values.extend([*value, *index]),
			Self::RangeAdvance { current, step, end } => values.extend([*current, *step, *end]),
			Self::Assert { condition, .. } => values.push(*condition),
			Self::Load { place, .. } => values.extend(&place.indices),
			Self::Store { place, value, .. } => {
				values.push(*value);
				values.extend(&place.indices);
			}
			Self::CheckedTake { checks } => {
				for check in checks {
					match check {
						Check::Selection { indices, .. } => values.extend(indices),
						Check::Power(id) => values.push(*id),
						Check::Reference(place) => values.extend(&place.indices),
					}
				}
			}
			Self::Gate {
				arguments,
				modifiers,
				..
			} => {
				values.extend(arguments);
				values.extend(powers(modifiers));
			}
			Self::Call {
				arguments,
				modifiers,
				..
			} => {
				for argument in arguments {
					match argument {
						CallArgument::Value(value) => values.push(*value),
						CallArgument::Reference { place, .. } => values.extend(&place.indices),
						CallArgument::Quantum => {}
					}
				}
				values.extend(call_powers(modifiers));
			}
			Self::Constant(_)
			| Self::Input { .. }
			| Self::AllocateArray { .. }
			| Self::Capture { .. }
			| Self::Allocate { .. }
			| Self::Take { .. }
			| Self::Put
			| Self::PutHeld
			| Self::Measure
			| Self::Reset
			| Self::Payload { .. }
			| Self::Barrier { .. } => {}
		}
		values
	}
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
