//! Executable SSA with explicit storage and memory-state block arguments.

mod edit;
mod ids;
mod instruction;
pub mod linear;
mod program;
mod types;
mod verify;

pub use edit::ValueAllocator;
pub use ids::{BlockHandle, BlockId, OracleId, ProgramId, RegionId, SlotId, SnapshotId, ValueId};
pub use instruction::{Block, Edge, Instruction, InstructionKind, Terminator};
pub use program::{BackendRequirements, Program, Region, VerifiedProgram};
pub use types::{
	Access, AccessMode, CallArgument, Effect, GateModifier, Interface, Place, Slot, Type, Value,
};
