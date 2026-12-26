//! Unprepared interpreter from aabfa1c (#137). Retire with the regions in ADR 0033.
//!
//! The input is the compiler's place-based program before quantum promotion.
//! This interpreter has its own frames, resource accounting, operand checks,
//! control flow and dispatch. Only the public backend and I/O contracts and
//! source language types are shared with the interpreter under test.

use crate::semantic::draft;
mod admission;
mod corpus;
mod dispatch;
mod engine;
mod frames;
mod runtime;
mod storage;
mod tests;

use super::{
	ClassicalValue, GateRequest, InterpreterLimits, OracleRequest, QuantumBackend, QuantumControl,
	RunInputs, RunOutput, RuntimeCause, RuntimeContext, RuntimeError,
};
use crate::{classical::ScalarValue, ssa};
use engine::Engine;
use runtime::{
	Address, Binding, Fault, Frame, GateBuffer, ModifierValues, OwnedGate, PreparedArgument,
	QuantumKind, RuntimeValue, Sink, VmResult, bit_value, gate_storage, scalar_from_i128,
};
use storage::{
	address_qubit_count, binding_address, edge_values, estimate_storage, get_value,
	index_runtime_value, initialize_binding, merge_broadcast_width, read_address, scalar_value,
	select_qubit, selected_argument, set_value, type_length, unique_qubits, validate_gate,
	validate_reference_aliases, validate_selected_aliases, write_address, zero_runtime_value,
};

pub(super) fn run<B: QuantumBackend>(
	program: &draft::Program,
	backend: &mut B,
	inputs: &RunInputs,
	captures: &[ScalarValue],
	limits: InterpreterLimits,
) -> Result<RunOutput, RuntimeError<B::Error>> {
	admission::inputs(program, inputs)
		.and_then(|()| admission::handlers::<B>(program))
		.and_then(|()| Engine::new(program, backend, inputs, captures, limits))
		.and_then(Engine::run)
		.map_err(|fault| (*fault).finish())
}

/// Compare the actual public executable with a fresh lowering of its
/// admitted syntax. The second lowering has independent owner IDs.
pub(super) struct Comparison {
	pub(super) draft: draft::Program,
	pub(super) checked: ssa::VerifiedProgram,
}
pub(super) fn comparison(
	module: crate::semantic::TypedModule,
) -> Result<Comparison, crate::semantic::SemanticError> {
	let draft = crate::semantic::lower(module.syntax(), crate::semantic::CompileLimits::default())?;
	Ok(Comparison {
		draft,
		checked: module.into_ssa()?,
	})
}
