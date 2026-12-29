//! Environment-bound preparation and native dispatch for finalized executable programs.
use crate::preparation::{
	ChannelId, MatrixId, NumericalRunToken, NumericalStamp, OracleId, Pools, RegisterShape,
	Requests, ResetId,
};
use crate::{
	Environment, Error, QubitCount, Register, RegisterDeployment, RegisterKind, Result,
	environment::{Reservation, RuntimeResources},
	error::{BackendResult, StructuredExecutionError},
	execution::{
		execute_matrix,
		profiles::{FixedGates, Operands},
	},
	values::reserve_vec,
};
use quest_compile::{
	DeploymentSnapshot, Executable, FusedRegion, LanguageError, MacroLocation, OracleFragment,
	Program, QuantumPayload, ScopedClaim, StructuredResources, TargetProgram, TargetRegion,
	dispatch_recipe::GateRecipeLibrary,
	language::{
		SourceMap,
		classical::ScalarValue,
		ssa::{self, InstructionKind},
		vm::{self, GateRequest, QuantumBackend},
	},
};
use std::collections::BTreeMap;

mod checked;
#[cfg(all(feature = "mpi", quest_native_mpi))]
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "collective callers join at the coordinated compiler switch"
	)
)]
#[expect(
	clippy::redundant_pub_crate,
	reason = "keep coherent admission private across the upcoming job switch"
)]
pub(crate) mod coherent;

mod sealed {
	pub trait Sealed {}
}

/// Sealed trait implemented strictly for finalized executable publications.
///
/// Covers `Program<Executable>`, `TargetProgram`, `TargetRegion`, and `FusedRegion`.
/// Non-finalized stages (`QuantumRegion`, `BoundRegion`, `Program<Verified>`)
/// are rejected at compile time.
pub trait Preparable: sealed::Sealed {
	#[doc(hidden)]
	fn into_prepared_input(self) -> std::result::Result<PreparedInput, LanguageError>;
}

#[doc(hidden)]
pub struct PreparedInput {
	qubits: usize,
	ssa: ssa::VerifiedProgram,
	dispatch: vm::PreparedDispatch,
	captures: Vec<ScalarValue>,
	payloads: BTreeMap<usize, QuantumPayload>,
	oracles: BTreeMap<usize, OracleFragment>,
	sources: SourceMap,
	locations: Vec<MacroLocation>,
	resources: StructuredResources,
	required_deployment: Option<DeploymentSnapshot>,
	claim: Option<ScopedClaim>,
	portable_plan: Option<Program<Executable>>,
}

impl sealed::Sealed for Program<Executable> {}
impl Preparable for Program<Executable> {
	fn into_prepared_input(self) -> std::result::Result<PreparedInput, LanguageError> {
		Ok(PreparedInput {
			qubits: self.num_qubits(),
			ssa: self.ssa().clone(),
			dispatch: self.dispatch().clone(),
			captures: self.captures().to_vec(),
			payloads: self.quantum_payloads().clone(),
			oracles: self.oracle_captures().clone(),
			sources: self.sources().clone(),
			locations: self.locations().to_vec(),
			resources: self.resources(),
			required_deployment: None,
			claim: None,
			portable_plan: Some(self),
		})
	}
}

impl sealed::Sealed for TargetProgram {}
impl Preparable for TargetProgram {
	fn into_prepared_input(self) -> std::result::Result<PreparedInput, LanguageError> {
		let view = self.as_target_plan();
		Ok(PreparedInput {
			qubits: view.num_qubits,
			ssa: view.ssa.clone(),
			dispatch: view.dispatch.clone(),
			captures: view.captures.to_vec(),
			payloads: view.payloads.clone(),
			oracles: view.oracles.clone(),
			sources: view.sources.clone(),
			locations: view.locations.to_vec(),
			resources: view.resources,
			required_deployment: Some(view.deployment),
			claim: Some(*self.claim()),
			portable_plan: None,
		})
	}
}

impl sealed::Sealed for TargetRegion {}
impl Preparable for TargetRegion {
	fn into_prepared_input(self) -> std::result::Result<PreparedInput, LanguageError> {
		self.into_target_program()?.into_prepared_input()
	}
}

impl sealed::Sealed for FusedRegion {}
impl Preparable for FusedRegion {
	fn into_prepared_input(self) -> std::result::Result<PreparedInput, LanguageError> {
		let exec = quest_compile::__compile_fused_for_runtime(&self)?;
		Ok(PreparedInput {
			qubits: exec.qubits,
			ssa: exec.ssa,
			dispatch: exec.dispatch,
			captures: exec.captures.to_vec(),
			payloads: exec.payloads.as_ref().clone(),
			oracles: exec.oracles.as_ref().clone(),
			sources: exec.sources,
			locations: exec.locations.to_vec(),
			resources: exec.resources,
			required_deployment: None,
			claim: None,
			portable_plan: None,
		})
	}
}

/// Validate a target publication's deployment against local environment capabilities
/// and explicit allocation modes BEFORE any native resource allocation.
const fn validate_local_deployment(
	resources: &RuntimeResources,
	required: Option<DeploymentSnapshot>,
) -> Result<()> {
	let Some(required) = required else {
		return Ok(());
	};
	if required.distributed() || required.nodes() != 1 || required.rank() != 0 {
		return Err(Error::DeploymentMismatch {
			reason: "local environment cannot execute a distributed target publication",
		});
	}
	let caps = resources.capabilities();
	let (_dist, gpu_mode, threads_mode) = resources.register_allocation_modes();
	if required.gpu() && (!caps.gpu || gpu_mode == 0) {
		return Err(Error::DeploymentMismatch {
			reason: "target publication requires GPU execution",
		});
	}
	if !required.gpu() && gpu_mode == 1 {
		return Err(Error::DeploymentMismatch {
			reason: "target publication requires CPU execution but environment forces GPU",
		});
	}
	if required.multithreaded() && (!caps.multithreaded || threads_mode == 0) {
		return Err(Error::DeploymentMismatch {
			reason: "target publication requires multithreaded execution",
		});
	}
	if !required.multithreaded() && threads_mode == 1 {
		return Err(Error::DeploymentMismatch {
			reason: "target publication requires single-threaded execution but environment forces multithreading",
		});
	}
	Ok(())
}

/// A prepared structured interpreter, bound to its environment.
///
/// One ledger walk over reachable payloads, reachable oracle captures, static gates,
/// and reachable resets admits its native resources before any is allocated. They drop
/// before the owning environment.
pub struct PreparedProgram<'env> {
	report: crate::PreparationReport,
	pools: Pools,
	execution: Execution,
	stamp: NumericalStamp<'env>,
	_reservation: Reservation<'env>,
	qubits: usize,
	claim: Option<ScopedClaim>,
	portable_plan: Option<Program<Executable>>,
}

#[expect(
	clippy::large_enum_variant,
	reason = "Keep the outgoing owner inline without adding an uncharged allocation during the compiler switch"
)]
enum Execution {
	Structured(Structured),
	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "awaits consuming compiler stage switch")
	)]
	Routines(checked::Routines),
}

// Removed with the outgoing compiler stages at the coordinated switch.
struct Structured {
	payloads: BTreeMap<usize, Payload>,
	static_gates: FixedGates,
	oracle_ids: BTreeMap<usize, (OracleId, bool)>,
	reset: Option<ResetId>,
	operands: Operands,
	ssa: ssa::VerifiedProgram,
	dispatch: vm::PreparedDispatch,
	captures: Vec<ScalarValue>,
	sources: SourceMap,
	locations: Vec<MacroLocation>,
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
	/// Transfer a finalized executable publication (`Program<Executable>`,
	/// `TargetProgram`, `TargetRegion`, or `FusedRegion`) into environment-bound resources.
	///
	/// # Errors
	/// Rejects deployment mismatches, native index/configuration limits, and memory
	/// limits transactionally before any native allocation.
	pub fn prepare<P: Preparable>(&self, plan: P) -> Result<PreparedProgram<'_>> {
		self.prepare_using(plan.into_prepared_input()?, None)
	}

	/// Prepare with a borrowed library of pure gate decompositions. A miss
	/// beyond the library's growth limits uses one private copy per action.
	/// The owner retains its handles independently, so the library may be
	/// reused or dropped before the first run.
	///
	/// # Errors
	/// As for [`Self::prepare`]. A failure can leave valid entries in the library.
	pub fn prepare_with_library<P: Preparable>(
		&self,
		plan: P,
		library: &mut GateRecipeLibrary,
	) -> Result<PreparedProgram<'_>> {
		self.prepare_using(plan.into_prepared_input()?, Some(library))
	}

	fn prepare_using(
		&self,
		plan: PreparedInput,
		library: Option<&mut GateRecipeLibrary>,
	) -> Result<PreparedProgram<'_>> {
		validate_local_deployment(&self.resources, plan.required_deployment)?;
		QubitCount::new(plan.qubits)?;
		let inputs = self.resources.preparation_inputs()?;
		let width = plan.qubits;
		let mut requests = Requests::new(&inputs, width)?.with_library(library);
		requests.fixed(
			plan.resources
				.ir_bytes
				.checked_add(plan.resources.source_bytes)
				.ok_or(Error::Overflow)?,
		)?;
		let reachable_payload_ids = plan.ssa.reachable_payloads();
		requests.fixed(
			reachable_payload_ids
				.len()
				.checked_mul(192)
				.ok_or(Error::Overflow)?,
		)?;
		let mut payloads = BTreeMap::new();
		for &id in reachable_payload_ids {
			let payload = plan
				.payloads
				.get(&id)
				.ok_or(Error::Value("missing reachable quantum payload"))?;
			let entry = match payload {
				QuantumPayload::Matrix {
					matrix,
					control_states,
				} => Payload::Matrix {
					variant: requests.matrix(matrix, control_states)?,
					controls: control_states.len(),
					width: payload.num_wires(),
				},
				QuantumPayload::Channel(channel) => Payload::Channel {
					channel: requests.channel(channel)?,
					width: channel.num_qubits(),
				},
			};
			payloads.insert(id, entry);
		}
		requests.fixed(
			plan.ssa
				.reachable_oracles()
				.len()
				.checked_mul(128)
				.ok_or(Error::Overflow)?,
		)?;
		let oracle_ids = requests.structured_oracles(width, &plan.ssa, &plan.oracles)?;
		let static_gates = FixedGates::request(&mut requests, plan.dispatch.gates())?;
		let reset = if plan.ssa.reachable_reset() {
			Some(requests.reset()?)
		} else {
			None
		};
		let operands = Operands::request(&mut requests)?;
		let admitted = requests.admit()?;
		let (reservation, _uploads) = admitted.reserve(&self.resources)?;
		let stamp = NumericalStamp::new(
			&self.resources,
			width,
			&admitted,
			&inputs,
			plan.required_deployment,
		);
		Ok(PreparedProgram {
			report: admitted.preparation_report(),
			pools: admitted.materialize()?,
			stamp,
			_reservation: reservation,
			qubits: width,
			execution: Execution::Structured(Structured {
				payloads,
				static_gates,
				oracle_ids,
				reset,
				operands,
				ssa: plan.ssa,
				dispatch: plan.dispatch,
				captures: plan.captures,
				sources: plan.sources,
				locations: plan.locations,
			}),
			claim: plan.claim,
			portable_plan: plan.portable_plan,
		})
	}
}
fn check_register_deployment(
	required: Option<DeploymentSnapshot>,
	actual: RegisterDeployment,
) -> Result<()> {
	let Some(required) = required else {
		return Ok(());
	};
	if actual.compiler_snapshot()? != required {
		return Err(Error::DeploymentMismatch {
			reason: "allocated register deployment differs from target publication deployment",
		});
	}
	Ok(())
}
impl<'env> PreparedProgram<'env> {
	/// Seed the process RNG once and execute each shot from the zero state.
	/// Checks all inputs before seeding. They remain fixed across shots while
	/// runtime feedback is evaluated per shot.
	///
	/// # Errors
	/// Rejects invalid inputs or seed counts, deployment mismatches (including under
	/// `ExecutionMode::Auto`), numerical configuration changes, allocation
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
		let inputs = self.admit_inputs(inputs)?;
		let bytes = match &self.execution {
			Execution::Structured(plan) => crate::output_storage::estimated_bytes(&plan.ssa)?,
			Execution::Routines(plan) => plan
				.operations
				.dispatch()
				.output_storage()
				.ok_or(Error::Overflow)?,
		}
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
		let count = QubitCount::new(self.qubits)?;
		let limits = vm::InterpreterLimits::default();
		let use_density = self.stamp.requires_density()
			|| self
				.stamp
				.required_deployment()
				.is_some_and(|d| d.kind() == quest_compile::DeploymentKind::DensityMatrix);
		if use_density {
			let mut register = environment.density_matrix(count)?;
			check_register_deployment(self.stamp.required_deployment(), register.deployment())?;
			environment.admit_seed_storage()?;
			quest_sys::set_qu_est_seeds(seeds).context("seeding sample batch")?;
			for _ in 0..shots.get() {
				register.init_zero()?;
				runs.push(self.run_admitted(&mut register, &inputs, limits, &token)?);
			}
		} else {
			let mut register = environment.state_vector(count)?;
			check_register_deployment(self.stamp.required_deployment(), register.deployment())?;
			environment.admit_seed_storage()?;
			quest_sys::set_qu_est_seeds(seeds).context("seeding sample batch")?;
			for _ in 0..shots.get() {
				register.init_zero()?;
				runs.push(self.run_admitted(&mut register, &inputs, limits, &token)?);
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
	/// Target deployment pinned by this prepared publication, if any.
	#[must_use]
	pub const fn target_deployment(&self) -> Option<DeploymentSnapshot> {
		self.stamp.required_deployment()
	}
	/// Optimization claim carried by this prepared publication, if any.
	#[must_use]
	pub const fn claim(&self) -> Option<&ScopedClaim> {
		self.claim.as_ref()
	}
	/// Original portable `Program<Executable>`, present ONLY for portable inputs
	/// (always `None` for `TargetProgram`, `TargetRegion`, and `FusedRegion`).
	#[must_use]
	pub const fn portable_plan(&self) -> Option<&Program<Executable>> {
		self.portable_plan.as_ref()
	}
	/// Static built-in dispatch records resolved and lowered once during preparation.
	#[must_use]
	pub const fn prepared_static_gates(&self) -> usize {
		match &self.execution {
			Execution::Structured(plan) => plan.static_gates.len(),
			Execution::Routines(plan) => plan.operations.fixed_lanes(),
		}
	}
	/// Active coherent definitions, counted once per snapshot and ordered
	/// control-sign profile. A static zero use contributes no profile.
	#[must_use]
	pub fn prepared_routine_profiles(&self) -> usize {
		match &self.execution {
			Execution::Structured(_) => 0,
			Execution::Routines(plan) => plan.operations.dispatch().prepared_routine_profiles(),
		}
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
	/// Distinct signed matrix descriptors across reachable payloads and oracle bodies.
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
	/// Execute against the current register state with default bounded limits.
	///
	/// # Errors
	/// An indeterminate register, stamp mismatch or invalid inputs reject the run
	/// without changing the register. After admission, any failure leaves the
	/// register indeterminate and returns no outputs or measurement results.
	/// Interpreter errors report completed measurements and resets per qubit.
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
	/// Reports the same failures as [`Self::run`], including exhausted limits.
	/// A failed run leaves the register indeterminate.
	pub fn run_with_limits<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		inputs: &vm::RunInputs,
		limits: vm::InterpreterLimits,
	) -> Result<vm::RunOutput> {
		register.require_determinate()?;
		let token = self.stamp.admit_run(
			RegisterShape::of(register),
			&self.stamp.environment().fingerprint()?,
		)?;
		let inputs = self.admit_inputs(inputs)?;
		self.run_admitted(register, &inputs, limits, &token)
	}
	fn admit_inputs<'a>(&self, inputs: &'a vm::RunInputs) -> Result<vm::AdmittedInputs<'a>> {
		match &self.execution {
			Execution::Structured(plan) => inputs.admit(&plan.ssa),
			Execution::Routines(plan) => plan.operations.dispatch().admit_inputs(inputs),
		}
		.map_err(|error| self.execution_error(error))
	}
	fn execution_error(&self, error: vm::RuntimeError<Error>) -> Error {
		let diagnostic = match &self.execution {
			Execution::Structured(plan) => {
				runtime_diagnostic(&error, &plan.sources, &plan.locations)
			}
			Execution::Routines(plan) => plan.source.diagnostic(&error),
		};
		Error::StructuredExecution(Box::new(StructuredExecutionError::new(error, diagnostic)))
	}
	fn run_admitted<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		inputs: &vm::AdmittedInputs<'_>,
		mut limits: vm::InterpreterLimits,
		token: &NumericalRunToken<'env>,
	) -> Result<vm::RunOutput> {
		self.stamp
			.verify_token(token, RegisterShape::of(register))?;
		register.run_admitted(|register| {
			let environment = self.stamp.environment();
			limits.storage_bytes = limits.storage_bytes.min(
				environment
					.memory_budget()
					.bytes()
					.saturating_sub(environment.allocated_bytes()),
			);
			let _run_storage = environment.reserve(limits.storage_bytes)?;
			match &mut self.execution {
				Execution::Structured(plan) => plan.run(&mut self.pools, register, inputs, limits),
				Execution::Routines(plan) => {
					plan.operations
						.run_admitted(&self.pools, register, inputs, limits)
				}
			}
			.map_err(|error| self.execution_error(error))
		})
	}
}
impl Structured {
	#[expect(
		clippy::result_large_err,
		reason = "Carry the original runtime cause, location and progress by value until the owner attaches source diagnostics"
	)]
	fn run<K: RegisterKind>(
		&mut self,
		pools: &mut Pools,
		register: &mut Register<'_, K>,
		inputs: &vm::AdmittedInputs<'_>,
		mut limits: vm::InterpreterLimits,
	) -> std::result::Result<vm::RunOutput, vm::RuntimeError<Error>> {
		if !self
			.ssa
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.any(|instruction| matches!(instruction.kind, InstructionKind::Call { .. }))
		{
			limits.call_frames = limits.call_frames.min(1);
		}
		let mut backend = Backend {
			register,
			reset: self.reset,
			pools,
			payloads: &self.payloads,
			static_gates: &self.static_gates,
			oracle_ids: &self.oracle_ids,
			operands: &mut self.operands,
		};
		vm::Interpreter::new(limits).run_admitted(
			&self.ssa,
			&self.dispatch,
			&mut backend,
			inputs,
			&self.captures,
		)
	}
}
fn runtime_diagnostic(
	error: &vm::RuntimeError<Error>,
	sources: &SourceMap,
	locations: &[MacroLocation],
) -> quest_compile::language::Diagnostic {
	let mut diagnostic = error.diagnostic(sources);
	if diagnostic.labels.is_empty()
		&& let Some(span) = diagnostic.occurrence
		&& let Some(location) = locations.iter().find(|location| location.span == span)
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
	static_gates: &'a FixedGates,
	oracle_ids: &'a BTreeMap<usize, (OracleId, bool)>,
	operands: &'a mut Operands,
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
		if wires.len() != width {
			return Err(Error::Value("numerical payload wire arity"));
		}
		let (controls, targets) = wires.split_at_checked(controls).ok_or(Error::Overflow)?;
		let targets = self
			.operands
			.wires(self.register, targets.iter().chain(controls).copied())?;
		match entry {
			Payload::Matrix { variant, .. } => {
				execute_matrix(self.pools.matrix(*variant)?, self.register, targets, false)
			}
			Payload::Channel { channel, .. } => {
				super::profiles::channel(self.register, self.pools, *channel, targets)
			}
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
		self.static_gates.execute(self.register, id)
	}
	fn apply_gate(&mut self, request: GateRequest<'_>) -> Result<()> {
		self.operands.gate(self.register, request, None)
	}
	fn measure(&mut self, qubit: usize) -> Result<bool> {
		Ok(self.register.measure(qubit)?.as_bool())
	}
	fn reset(&mut self, qubit: usize) -> Result<()> {
		super::profiles::reset(self.register, self.pools, self.reset, qubit)
	}
	fn barrier(&mut self, qubits: &[usize]) -> Result<()> {
		for qubit in qubits {
			self.register.check_qubit(*qubit)?;
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests;
