//! Environment-bound preparation and native dispatch for structured SSA.
use crate::preparation::{
	ChannelId, MatrixId, NumericalStamp, OracleId, Pools, RegisterShape, Requests, ResetId,
	RunToken,
};
use crate::{
	Environment, Error, Outcome, QubitCount, Register, RegisterKind, Result,
	environment::Reservation,
	error::{BackendResult, StructuredExecutionError},
	execution::{NativeControls, apply_action, execute_matrix, gate::StaticGate},
	values::reserve_vec,
};
use quest_compile::{
	Executable, Program, QuantumPayload,
	dispatch_recipe::GateRecipeLibrary,
	language::{
		ssa::InstructionKind,
		vm::{self, GateRequest, QuantumBackend},
	},
};
use std::collections::BTreeMap;

/// A prepared structured interpreter, bound to its environment.
///
/// One ledger walk over payloads, reachable oracle captures, static gates and
/// resets admits its native resources before any is allocated. They drop before
/// the owning environment.
pub struct PreparedProgram<'env> {
	report: crate::PreparationReport,
	pools: Pools,
	payloads: BTreeMap<usize, Payload>,
	static_gates: Vec<(vm::DispatchId, StaticGate)>,
	oracle_ids: BTreeMap<usize, (OracleId, bool)>,
	reset: Option<ResetId>,
	controls: NativeControls,
	targets: Vec<i32>,
	stamp: NumericalStamp<'env>,
	_reservation: Reservation<'env>,
	plan: Program<Executable>,
}
/// A numerical payload with the id of its native resource.
enum Payload {
	Matrix {
		variant: MatrixId,
		controls: usize,
		width: usize,
	},
	Channel {
		channel: ChannelId,
		width: usize,
	},
}
/// Results of independent zero-initialized executions, using the same result
/// model as `run`. Keeping every run preserves feedback paths and step counts.
#[derive(Debug)]
pub struct SampleResult {
	pub runs: Vec<vm::RunOutput>,
	pub seeds: Vec<u32>,
}
impl Environment {
	/// Transfer an independently verified structured plan into environment-bound resources.
	///
	/// # Errors
	/// Rejects native index, configuration and memory limits transactionally.
	pub fn prepare(&self, plan: Program<Executable>) -> Result<PreparedProgram<'_>> {
		self.prepare_using(plan, None)
	}

	/// Prepare with a borrowed library of pure gate decompositions. A miss
	/// beyond the library's growth limits uses one private copy per action.
	/// The owner retains its handles independently, so the library may be
	/// reused or dropped before the first run.
	///
	/// # Errors
	/// As for [`Self::prepare`]. A failure can leave valid entries in the library.
	pub fn prepare_with_library(
		&self,
		plan: Program<Executable>,
		library: &mut GateRecipeLibrary,
	) -> Result<PreparedProgram<'_>> {
		self.prepare_using(plan, Some(library))
	}

	fn prepare_using(
		&self,
		plan: Program<Executable>,
		library: Option<&mut GateRecipeLibrary>,
	) -> Result<PreparedProgram<'_>> {
		QubitCount::new(plan.num_qubits())?;
		let inputs = self.resources.preparation_inputs()?;
		let width = plan.num_qubits();
		let mut requests = Requests::new(&inputs, width)?.with_library(library);
		requests.fixed(
			plan.resources()
				.ir_bytes
				.checked_add(plan.resources().source_bytes)
				.ok_or(Error::Overflow)?,
		)?;
		requests.fixed(
			plan.quantum_payloads()
				.len()
				.checked_mul(192)
				.ok_or(Error::Overflow)?,
		)?;
		let mut payloads = BTreeMap::new();
		for (&id, payload) in plan.quantum_payloads() {
			let entry = match payload {
				QuantumPayload::Matrix {
					matrix,
					control_states,
				} => Payload::Matrix {
					variant: requests.matrix(matrix, control_states)?,
					controls: control_states.len(),
					width: payload.num_wires(),
				},
				QuantumPayload::Channel { kraus } => Payload::Channel {
					channel: requests.channel(kraus)?,
					width: payload.num_wires(),
				},
			};
			payloads.insert(id, entry);
		}
		requests.fixed(
			plan.oracle_captures()
				.len()
				.checked_mul(128)
				.ok_or(Error::Overflow)?,
		)?;
		let oracle_ids = requests.structured_oracles(&plan)?;
		let (count, bytes) = static_storage(plan.dispatch())?;
		requests.fixed(bytes)?;
		let mut static_gates = reserve_vec(count)?;
		// Prepared dispatch yields ascending occurrence/lane IDs for binary search.
		for (id, request) in plan.dispatch().gates() {
			static_gates.push((id, StaticGate::prepare(&mut requests, request, width)?));
		}
		let reset = if plan
			.ssa()
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.any(|instruction| matches!(instruction.kind, InstructionKind::Reset { .. }))
		{
			Some(requests.reset()?)
		} else {
			None
		};
		requests.scratch(width.checked_mul(32).ok_or(Error::Overflow)?)?;
		let controls = NativeControls::with_capacity(width, false)?;
		let targets = reserve_vec(width)?;
		let admitted = requests.admit()?;
		let (reservation, _uploads) = admitted.reserve(&self.resources)?;
		let stamp = NumericalStamp::new(&self.resources, width, &admitted, &inputs);
		Ok(PreparedProgram {
			report: admitted.preparation_report(),
			pools: admitted.materialize()?,
			payloads,
			static_gates,
			oracle_ids,
			reset,
			controls,
			targets,
			stamp,
			_reservation: reservation,
			plan,
		})
	}
}
fn static_storage(dispatch: &vm::PreparedDispatch) -> Result<(usize, usize)> {
	dispatch
		.gates()
		.try_fold((0usize, 0usize), |(count, bytes), (_, request)| {
			let operands =
				StaticGate::operand_bytes(request.targets.len(), request.controls.len())?;
			let bytes = bytes
				.checked_add(size_of::<(vm::DispatchId, StaticGate)>())
				.and_then(|n| n.checked_add(operands))
				.ok_or(Error::Overflow)?;
			Ok((count.checked_add(1).ok_or(Error::Overflow)?, bytes))
		})
}
impl<'env> PreparedProgram<'env> {
	/// Seed the process RNG once and execute each shot from the zero state.
	/// Inputs remain fixed across shots; runtime feedback is evaluated per shot.
	///
	/// # Errors
	/// Rejects invalid seed counts, numerical configuration changes, allocation
	/// limits, and execution failures. Returns no partial batch after a failure.
	pub fn sample_zeroed(
		&mut self,
		shots: crate::Shots,
		seeds: &[u32],
		inputs: &vm::RunInputs,
	) -> Result<SampleResult> {
		if seeds.is_empty() || seeds.len() > 16 {
			return Err(Error::Value(
				"sampling requires between 1 and 16 explicit RNG seeds",
			));
		}
		let environment = self.stamp.environment();
		// Once per batch, before any storage, seeding or register.
		let token = self.stamp.admit_environment(&environment.fingerprint()?)?;
		let bytes = crate::output_storage::estimated_bytes(self.plan.ssa())?
			.checked_mul(shots.get())
			.and_then(|n| {
				seeds
					.len()
					.checked_mul(size_of::<u32>())
					.and_then(|seed_bytes| n.checked_add(seed_bytes))
			})
			.ok_or(Error::Overflow)?;
		let _storage = environment.reserve(bytes)?;
		let mut runs = reserve_vec(shots.get())?;
		let mut recorded_seeds = reserve_vec(seeds.len())?;
		recorded_seeds.extend_from_slice(seeds);
		environment.admit_seed_storage()?;
		quest_sys::set_qu_est_seeds(seeds).context("seeding sample batch")?;
		let count = QubitCount::new(self.plan.num_qubits())?;
		let limits = vm::InterpreterLimits::default();
		if self.stamp.requires_density() {
			let mut register = environment.density_matrix(count)?;
			for _ in 0..shots.get() {
				register.init_zero()?;
				runs.push(self.run_admitted(&mut register, inputs, limits, &token)?);
			}
		} else {
			let mut register = environment.state_vector(count)?;
			for _ in 0..shots.get() {
				register.init_zero()?;
				runs.push(self.run_admitted(&mut register, inputs, limits, &token)?);
			}
		}
		Ok(SampleResult {
			runs,
			seeds: recorded_seeds,
		})
	}
	/// Resources retained by this owner, counted once per preparation.
	#[must_use]
	pub const fn preparation_report(&self) -> crate::PreparationReport {
		self.report
	}

	/// Static built-in dispatch records resolved and lowered once during preparation.
	#[must_use]
	pub const fn prepared_static_gates(&self) -> usize {
		self.static_gates.len()
	}

	/// Distinct shared canonical oracle bodies retained in native preparation.
	#[must_use]
	pub const fn prepared_oracle_bodies(&self) -> usize {
		self.pools.oracle_bodies()
	}
	/// Distinct numerical/control variants used by reachable oracle bodies.
	#[must_use]
	pub const fn prepared_oracle_matrix_variants(&self) -> usize {
		self.pools.oracle_matrix_variants()
	}
	/// Distinct signed matrix descriptors across payloads and reachable oracle bodies.
	#[must_use]
	pub const fn prepared_matrix_variants(&self) -> usize {
		self.pools.matrix_variants()
	}
	/// Physical forward and adjoint pairs. Dense unitary descriptors can share
	/// a pair when their retained storage and numerical evidence agree.
	#[must_use]
	pub const fn prepared_matrix_pairs(&self) -> usize {
		self.pools.matrix_pairs()
	}
	#[must_use]
	pub const fn plan(&self) -> &Program<Executable> {
		&self.plan
	}
	/// Execute against the current register state with default bounded limits.
	///
	/// # Errors
	/// Reports configuration, input or runtime failure with the completed quantum prefix.
	pub fn run<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		inputs: &vm::RunInputs,
	) -> Result<vm::RunOutput> {
		self.run_with_limits(register, inputs, vm::InterpreterLimits::default())
	}
	/// Execute with explicit step, call-frame and storage budgets.
	///
	/// # Errors
	/// Rejects resource admission before execution; later failures retain completed effects.
	pub fn run_with_limits<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		inputs: &vm::RunInputs,
		limits: vm::InterpreterLimits,
	) -> Result<vm::RunOutput> {
		let token = self.stamp.admit_run(
			RegisterShape::of(register),
			&self.stamp.environment().fingerprint()?,
		)?;
		self.run_admitted(register, inputs, limits, &token)
	}
	fn run_admitted<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		inputs: &vm::RunInputs,
		mut limits: vm::InterpreterLimits,
		token: &RunToken<'env>,
	) -> Result<vm::RunOutput> {
		debug_assert!(
			self.stamp.accepts(token) && token.is_for(RegisterShape::of(register)),
			"a program runs only on a register its run admission admitted"
		);
		let environment = self.stamp.environment();
		// Limits are upper bounds. Programs with no calls need one frame, and
		// the interpreter must share the environment's remaining memory budget.
		if !self
			.plan
			.ssa()
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.any(|instruction| matches!(instruction.kind, InstructionKind::Call { .. }))
		{
			limits.call_frames = limits.call_frames.min(1);
		}
		limits.storage_bytes = limits.storage_bytes.min(
			environment
				.memory_budget()
				.bytes()
				.saturating_sub(environment.allocated_bytes()),
		);
		let _run_storage = environment.reserve(limits.storage_bytes)?;
		let mut backend = Backend {
			register,
			reset: self.reset,
			pools: &mut self.pools,
			payloads: &self.payloads,
			static_gates: &self.static_gates,
			oracle_ids: &self.oracle_ids,
			controls: &mut self.controls,
			targets: &mut self.targets,
		};
		vm::Interpreter::new(limits)
			.run_prepared(
				self.plan.ssa(),
				self.plan.dispatch(),
				&mut backend,
				inputs,
				self.plan.captures(),
			)
			.map_err(|error| {
				let diagnostic = runtime_diagnostic(&error, &self.plan);
				Error::StructuredExecution(Box::new(StructuredExecutionError::new(
					error, diagnostic,
				)))
			})
	}
}
fn runtime_diagnostic(
	error: &vm::RuntimeError<Error>,
	plan: &Program<Executable>,
) -> quest_compile::language::Diagnostic {
	let mut diagnostic = error.diagnostic(plan.sources());
	if diagnostic.labels.is_empty()
		&& let Some(span) = diagnostic.occurrence
		&& let Some(location) = plan
			.locations()
			.iter()
			.find(|location| location.span == span)
	{
		diagnostic.notes.push(format!(
			"Rust source location: {}:{}:{}",
			location.file, location.line, location.column
		));
	}
	diagnostic
}
struct Backend<'a, 'env, K: RegisterKind> {
	register: &'a mut Register<'env, K>,
	reset: Option<ResetId>,
	pools: &'a mut Pools,
	payloads: &'a BTreeMap<usize, Payload>,
	static_gates: &'a [(vm::DispatchId, StaticGate)],
	oracle_ids: &'a BTreeMap<usize, (OracleId, bool)>,
	controls: &'a mut NativeControls,
	targets: &'a mut Vec<i32>,
}
impl<K: RegisterKind> Backend<'_, '_, K> {
	fn payload(&mut self, capture: usize, wires: &[usize]) -> Result<()> {
		let entry = self
			.payloads
			.get(&capture)
			.ok_or(Error::Value("unprepared numerical payload"))?;
		let (width, controls) = match entry {
			Payload::Matrix {
				width, controls, ..
			} => (*width, *controls),
			Payload::Channel { width, .. } => (*width, 0),
		};
		if wires.len() != width || width.max(1) > self.targets.capacity() {
			return Err(Error::Value("numerical payload wire arity"));
		}
		self.targets.clear();
		// Native matrix recipes embed targets in low bits, controls in high bits.
		for &wire in wires
			.get(controls..)
			.ok_or(Error::Overflow)?
			.iter()
			.chain(wires.get(..controls).ok_or(Error::Overflow)?)
		{
			self.targets.push(self.register.check_qubit(wire)?);
		}
		if self.targets.is_empty() {
			self.targets.push(self.register.check_qubit(0)?);
		}
		match entry {
			Payload::Matrix { variant, .. } => execute_matrix(
				self.pools.matrix(*variant)?,
				self.register,
				self.targets,
				false,
			),
			Payload::Channel { channel, .. } => quest_sys::mix_kraus_map(
				self.register.pin(),
				self.targets,
				self.pools.channel(*channel)?,
			)
			.context("executing numerical channel"),
		}
	}
}
impl<K: RegisterKind> QuantumBackend for Backend<'_, '_, K> {
	type Error = Error;
	const PAYLOAD: Option<vm::PayloadHandler<Self>> = Some(Self::payload);
	const ORACLE: Option<vm::OracleHandler<Self>> = Some(|backend, request| {
		let &(body, adjoint) = backend
			.oracle_ids
			.get(&request.capture)
			.ok_or(Error::Value("unprepared structured oracle"))?;
		backend.pools.run_oracle(
			body,
			request.targets,
			request.controls,
			adjoint ^ request.adjoint,
			backend.register,
		)
	});

	fn apply_prepared_gate(&mut self, id: vm::DispatchId, _request: GateRequest<'_>) -> Result<()> {
		let (_, gate) = self
			.static_gates
			.binary_search_by_key(&id, |(key, _)| *key)
			.ok()
			.and_then(|index| self.static_gates.get(index))
			.ok_or(Error::Value("missing static dispatch"))?;
		gate.execute(self.register)
	}
	fn apply_gate(&mut self, request: GateRequest<'_>) -> Result<()> {
		self.targets.clear();
		for target in request.targets {
			if self.targets.len() == self.targets.capacity() {
				return Err(Error::Value("target scratch capacity exceeded"));
			}
			self.targets.push(self.register.check_qubit(*target)?);
		}
		self.controls.load(
			request
				.controls
				.iter()
				.map(|control| Ok((self.register.check_qubit(control.qubit)?, control.positive))),
			self.targets.first().copied(),
		)?;
		apply_action(
			self.register,
			request.action()?,
			self.targets,
			self.controls,
		)
	}
	fn measure(&mut self, qubit: usize) -> Result<bool> {
		Ok(self.register.measure(qubit)?.as_bool())
	}
	fn reset(&mut self, qubit: usize) -> Result<()> {
		let target = self.register.check_qubit(qubit)?;
		if self.register.is_density() {
			let reset = self
				.reset
				.ok_or(Error::Value("missing prepared reset map"))?;
			quest_sys::mix_kraus_map(self.register.pin(), &[target], self.pools.reset(reset)?)
				.context("resetting structured density qubit")
		} else {
			if self.register.measure(qubit)? == Outcome::One {
				self.register.x(qubit)?;
			}
			Ok(())
		}
	}
	fn barrier(&mut self, qubits: &[usize]) -> Result<()> {
		for qubit in qubits {
			self.register.check_qubit(*qubit)?;
		}
		Ok(())
	}
}
