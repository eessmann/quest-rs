//! Owned linear SSA candidates. Deserializing a candidate confers no proof
//! of types, origins, ownership, use counts or effect ordering.
//!
//! [`Program::verify`] checks those properties on the candidate as supplied.
//! [`Program::verify_target`] also accepts target-fused oracle regions.
//!
//! Each linear definition is local to one block. Its ID belongs to a
//! program-wide namespace distinct from that of classical values.
//! Region entry arguments correspond to quantum parameters in signature
//! order. Allocations add the owned slots in slot order. Every subsequent
//! block receives all these positions, including untouched ones. A whole
//! width-one slot is a qubit, regardless of its declaration syntax.
//! The order token comes last on every block interface.
//!
//! Classical block arguments and edges keep their own memory state.
//! An instruction's quantum tuple preserves positions through gates,
//! calls, barriers, payloads, measurements and resets. A swap is a gate.
//! The order token advances through measurements, resets, potential
//! classical failures and calls containing them. The instruction's linear
//! iterators include this token last, so consumers can inspect every use
//! and definition without treating ordering as a qubit dependency.

pub(crate) mod bindings;
#[doc(hidden)]
pub use bindings::edit as gate_edits;
mod edit;
mod instruction;
mod publication;
mod routine;
#[cfg(feature = "templates")]
#[cfg_attr(
	not(test),
	expect(dead_code, reason = "private encoding until the stored program switch")
)]
pub(crate) mod storage;
#[cfg(test)]
mod tests;
mod verify;

pub(crate) mod dominance;
mod ids;
mod program;
mod types;
pub use edit::ValueAllocator;
pub use ids::{
	BlockHandle, BlockId, LinearId, OracleId, ProgramId, RegionId, RoutineId, SlotId, SnapshotId,
	ValueId,
};
pub use instruction::{CallArgument, Check, Instruction, InstructionKind, Order};
pub use instruction::{Edge, Terminator};
pub use program::{BackendRequirements, Region};
pub use publication::VerifiedProgram;
pub use routine::captures::Captures;
pub use routine::{
	CallModifiers, CoherentBody, CoherentInstruction, CoherentOperation, PhaseTerm, PowerFactor,
	RepeatCount, Repetition, Routine, RoutineAngle, RoutineBinding, RoutineBody, RoutineKind,
	RoutineProgram,
};
pub use types::{Access, AccessMode, Effect, GateModifier, Interface, Place, Slot, Type, Value};
pub use verify::routines::{RoutineRequirements, VerifiedRoutineProgram};

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LinearType {
	Qubit,
	/// The sparse list records the elements out, in take order.
	Register {
		width: usize,
		out: Vec<usize>,
	},
	/// Caller-local remainder after a checked take. Count is the number of
	/// selections to restore for this input, in their original order.
	Held {
		width: usize,
		count: usize,
	},
	Order,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearValue {
	pub id: LinearId,
	pub ty: LinearType,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Block<R = RegionId, M = Vec<GateModifier>> {
	pub id: BlockId,
	pub region: R,
	pub arguments: Vec<Value>,
	pub linear_arguments: Vec<LinearValue>,
	pub instructions: Vec<Instruction<R, M>>,
	pub terminator: Option<Terminator>,
	/// One tuple of whole values for the chosen successor or region exit.
	/// Both arms of a branch pass this exact tuple, consuming it once.
	pub linear_outputs: Vec<LinearId>,
	pub predecessors: Vec<BlockId>,
	pub sealed: bool,
}

/// Mutable candidate for independent verification.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Program {
	pub id: ProgramId,
	pub entry: RegionId,
	pub regions: Vec<Region>,
	pub blocks: Vec<Block>,
	pub slots: Vec<Slot>,
}

impl<R, M> Block<R, M> {
	/// Each classical CFG edge paired with the linear tuple it passes.
	/// On exit the region receives `linear_outputs` directly.
	pub fn successors(&self) -> impl Iterator<Item = (&Edge, &[LinearId])> {
		self.terminator
			.iter()
			.flat_map(Terminator::edges)
			.map(|edge| (edge, self.linear_outputs.as_slice()))
	}
}
