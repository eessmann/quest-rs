//! Core quantum region model: gates, operations, operands, and instruction occurrences.

mod gate;
mod occurrence;
mod operation;

pub use gate::{
	BitId, BoundGate, Control, ControlState, Gate, GateAction, GateDefinitionId, OccurrenceId,
	QubitId,
};
pub(crate) use occurrence::StoredOccurrence;
pub use occurrence::{Instruction, Occurrence, SourceSpan};
pub use operation::{
	BitAccess, MappedOperands, Operands, Operation, SemanticOperation, remap_operands,
};
