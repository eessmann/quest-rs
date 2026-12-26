//! Executable SSA with explicit storage and memory-state block arguments.

mod edit;
mod ids;
mod instruction;
pub mod linear;
mod program;
mod quantum;
mod quantum_flow;
mod types;
mod verify;

pub use edit::ValueAllocator;
pub use ids::{BlockHandle, BlockId, OracleId, ProgramId, RegionId, SlotId, SnapshotId, ValueId};
pub use instruction::{Block, Edge, Instruction, InstructionKind, Terminator};
pub use program::{BackendRequirements, Program, Region, VerifiedProgram};
pub use quantum::{QuantumDag, QuantumNode};
pub use quantum_flow::{
	AliasRelation, QuantumEdge, QuantumEvent, QuantumFact, QuantumFlow, QuantumFlowLimits,
	QuantumFlowUsage, QuantumStorage, QuantumVersion,
};
pub use types::{
	Access, AccessMode, CallArgument, Effect, GateModifier, Interface, Place, Slot, Type, Value,
};
