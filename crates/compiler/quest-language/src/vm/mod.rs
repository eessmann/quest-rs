//! Bounded execution of independently verified SSA.

#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "admitted program access awaits coherent preparation"
	)
)]
pub(crate) mod caller;
mod coherent;
#[doc(hidden)]
pub use coherent::finite::{FiniteReplay, NestedCall};
#[doc(hidden)]
pub mod direct;
mod dispatch;
mod error;
mod execution;
mod interface;
mod prepared;
#[cfg(test)]
mod reference;
pub(crate) mod repetition;
mod runtime;
mod storage;
mod value;

use error::{Fault, VmResult};
pub use error::{RuntimeCause, RuntimeContext, RuntimeError};
pub use execution::{Interpreter, output_storage, prepare_dispatch, runtime_storage};
#[doc(hidden)]
pub use interface::AdmittedInputs;
pub use interface::{
	ChannelHandler, ChannelRequest, GateRequest, InputError, InterpreterLimits, MatrixHandler,
	MatrixRequest, OracleHandler, OracleRequest, PayloadHandler, QuantumBackend, QuantumControl,
	RunInputs, RunOutput,
};
pub use prepared::{DispatchId, PreparedDispatch};
use runtime::{
	Address, Binding, Frame, GateBuffer, ModifierValues, OwnedGate, QuantumKind, RuntimeValue,
	Sink, bit_value, gate_storage,
};
use storage::{classical_matches, get_value, scalar_value, set_value};
pub use value::ClassicalValue;
