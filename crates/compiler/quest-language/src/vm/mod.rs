//! Bounded execution of independently verified SSA.

mod dispatch;
mod engine;
mod error;
mod frames;
mod interface;
pub mod linear;
mod prepared;
#[cfg(test)]
mod reference;
mod runtime;
mod storage;

use engine::Engine;
use error::{Fault, VmResult};
pub use error::{RuntimeCause, RuntimeContext, RuntimeError};
#[doc(hidden)]
pub use interface::AdmittedInputs;
pub use interface::{
	ClassicalValue, GateRequest, InputError, InterpreterLimits, OracleHandler, OracleRequest,
	PayloadHandler, QuantumBackend, QuantumControl, RunInputs, RunOutput,
};
pub use prepared::{DispatchId, PreparedDispatch, prepare_dispatch};
pub use runtime::Interpreter;
use runtime::{
	Address, Binding, Frame, GateBuffer, ModifierValues, OwnedGate, PreparedArgument, QuantumKind,
	RuntimeValue, Sink, bit_value, gate_storage, scalar_from_i128,
};
use storage::{
	address_qubit_count, binding_address, classical_matches, edge_values, estimate_storage,
	get_value, index_runtime_value, initialize_binding, merge_broadcast_width, read_address,
	scalar_value, select_qubit, selected_argument, set_value, type_length, unique_qubits,
	validate_gate, validate_reference_aliases, validate_selected_aliases, write_address,
	zero_runtime_value,
};
pub use storage::{output_storage, runtime_storage};
