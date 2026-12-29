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
		let mut backend = Backend::new(register, self, pools);
		dispatch.run_admitted(&mut backend, inputs, limits)
	}
}

pub(in crate::execution) struct Backend<'a, 'env, K: RegisterKind> {
	register: &'a mut Register<'env, K>,
	operations: &'a mut PreparedOperations,
	pools: &'a Pools,
}

impl<'a, 'env, K: RegisterKind> Backend<'a, 'env, K> {
	pub(in crate::execution) const fn new(
		register: &'a mut Register<'env, K>,
		operations: &'a mut PreparedOperations,
		pools: &'a Pools,
	) -> Self {
		Self {
			register,
			operations,
			pools,
		}
	}
}

pub(in crate::execution) fn matrix<K: RegisterKind>(
	backend: &mut Backend<'_, '_, K>,
	request: vm::MatrixRequest<'_>,
) -> Result<()> {
	backend
		.operations
		.matrix(backend.register, backend.pools, request)
}

impl<K: RegisterKind> QuantumBackend for Backend<'_, '_, K> {
	type Error = Error;
	const CHANNEL: Option<vm::ChannelHandler<Self>> =
		Some(|this, request| this.operations.channel(this.register, this.pools, request));
	const MATRIX: Option<vm::MatrixHandler<Self>> = Some(matrix);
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

#[cfg(all(feature = "mpi", quest_native_mpi))]
impl PreparedOperations {
	/// Retain the original dispatch for binding lookups during the
	/// exclusive replay borrow. Only positive visits need native handles.
	pub(in crate::execution) fn active<M: Copy>(
		requests: &mut super::Requests<'_>,
		dispatch: &super::PreparedDispatch,
		closed: &super::PreparedDispatch<vm::direct::prepared::Closed<M>>,
	) -> Result<Self> {
		let matrices = super::ProfileMatrices::request(requests, closed.matrices())?;
		let fixed = super::FixedGates::request(requests, closed.fixed_gates())?;
		let mut actions = Vec::new();
		for (index, action) in closed.constant_actions() {
			requests.grow(&mut actions)?;
			actions.push((index, requests.gate_pair(action)?));
		}
		Ok(Self {
			dispatch: dispatch.clone(),
			channels: Vec::new(),
			reset: None,
			matrices,
			fixed,
			constants: super::Constants::Active(actions),
			operands: super::Operands::request(requests)?,
		})
	}
}
