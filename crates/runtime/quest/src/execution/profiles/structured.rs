//! The native effects of a checked structured program.
use super::{Error, GateRequest, Pools, PreparedOperations, Register, RegisterKind, Result};
use quest_compile::language::vm::{self, QuantumBackend};

impl PreparedOperations {
	#[expect(
		clippy::result_large_err,
		reason = "Carry the original runtime cause, location and progress by value until the owner attaches source diagnostics"
	)]
	pub(in crate::execution) fn run_admitted<K: RegisterKind>(
		&mut self,
		pools: &Pools,
		register: &mut Register<'_, K>,
		inputs: &vm::AdmittedInputs<'_>,
		limits: vm::InterpreterLimits,
	) -> std::result::Result<vm::RunOutput, vm::RuntimeError<Error>> {
		let dispatch = self.dispatch.clone();
		let mut backend = Backend {
			register,
			operations: self,
			pools,
		};
		dispatch.run_admitted(&mut backend, inputs, limits)
	}
}

struct Backend<'a, 'env, K: RegisterKind> {
	register: &'a mut Register<'env, K>,
	operations: &'a mut PreparedOperations,
	pools: &'a Pools,
}

impl<K: RegisterKind> QuantumBackend for Backend<'_, '_, K> {
	type Error = Error;
	const CHANNEL: Option<vm::ChannelHandler<Self>> =
		Some(|this, request| this.operations.channel(this.register, this.pools, request));
	const MATRIX: Option<vm::MatrixHandler<Self>> =
		Some(|this, request| this.operations.matrix(this.register, this.pools, request));
	fn apply_prepared_gate(&mut self, id: vm::DispatchId, gate: GateRequest<'_>) -> Result<()> {
		self.operations.gate(self.register, Some(id), gate)
	}
	fn apply_gate(&mut self, gate: GateRequest<'_>) -> Result<()> {
		self.operations.gate(self.register, None, gate)
	}
	fn measure(&mut self, qubit: usize) -> Result<bool> {
		Ok(self.register.measure(qubit)?.as_bool())
	}
	fn reset(&mut self, qubit: usize) -> Result<()> {
		self.operations.reset(self.register, self.pools, qubit)
	}
	fn barrier(&mut self, qubits: &[usize]) -> Result<()> {
		for qubit in qubits {
			self.register.check_qubit(*qubit)?;
		}
		Ok(())
	}
}
