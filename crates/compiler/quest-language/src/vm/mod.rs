//! Bounded execution of independently verified SSA.

#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "the routine walk consumes admitted calls at cutover"
	)
)]
pub(crate) mod caller;
#[cfg_attr(
	not(test),
	expect(dead_code, reason = "awaits the CFG interpreter switch")
)]
mod coherent;
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "pending coordinated interpreter and dispatch switch"
	)
)]
pub(crate) mod direct;
mod dispatch;
mod error;
mod execution;
mod interface;
mod prepared;
#[cfg(test)]
mod reference;
#[cfg_attr(not(test), expect(dead_code, reason = "pending routine execution"))]
pub(crate) mod repetition;
mod runtime;
mod storage;

use error::{Fault, VmResult};
pub use error::{RuntimeCause, RuntimeContext, RuntimeError};
pub use execution::{Interpreter, output_storage, prepare_dispatch, runtime_storage};
#[doc(hidden)]
pub use interface::AdmittedInputs;
pub use interface::{
	ChannelHandler, ChannelRequest, ClassicalValue, GateRequest, InputError, InterpreterLimits,
	MatrixHandler, MatrixRequest, OracleHandler, OracleRequest, PayloadHandler, QuantumBackend,
	QuantumControl, RunInputs, RunOutput,
};
pub use prepared::{DispatchId, PreparedDispatch};
use runtime::{
	Address, Binding, Frame, GateBuffer, ModifierValues, OwnedGate, QuantumKind, RuntimeValue,
	Sink, bit_value, gate_storage,
};
use storage::{
	binding_address, classical_matches, edge_values, get_value, index_runtime_value,
	initialize_binding, read_address, scalar_value, set_value, type_length, write_address,
	zero_runtime_value,
};
