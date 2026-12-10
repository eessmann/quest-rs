//! Shape A, closure-scoped step: the three real operations, plus `project` to show
//! a `&mut self` call site. Compare with `crates/quest/src/collective.rs:224-381`
//! and `crates/quest/src/qsvt/matching_lcu/collective.rs:250-445`.
use crate::domain::*;
use crate::protocol::Sequence;
use crate::sim::Operation;

/// Today: `begin` (~8 rounds) + 1 `agree_result`, and a fallible `self.size()?`
/// between them (issue #2). Here: 1 agreement, with the handshake and `count`
/// riding on it.
///
/// # Errors
/// This rank's admission error, or a rejection.
pub fn state_vector<'e, 'c>(
	env: &'e CollectiveEnvironment<'c>,
	count: QubitCount,
) -> Result<CollectiveRegister<'e, 'c>> {
	env.comm.step(Operation::StateVector, &[], |step| {
		step.require_equal(&(count.get() as u64).to_le_bytes());
		if count.dimension() < step.ranks() {
			return Err(Error::Value(
				"distributed register requires at least one amplitude per rank",
			));
		}
		let admission = Register::admit_allocation(&env.resources, count)?;
		step.commit(admission, |admission, id| {
			Ok(CollectiveRegister {
				inner: Register::allocate_admitted(admission, count, env.comm)?,
				environment: env,
				id,
			})
		})
	})
}

/// Today: `begin` + 10 `agree_result` + 2 `equal`. Here: one phase. Everything
/// before the commit point is local, so it is one closure of plain `?` code; the
/// two payloads are compared as digests on the single agreement.
///
/// # Errors
/// This rank's admission error, or a rejection.
pub fn prepare<'e, 'c>(
	env: &'e CollectiveEnvironment<'c>,
	program: Program,
) -> Result<CollectivePreparedProgram<'e, 'c>> {
	env.comm.step(Operation::Prepare, &[], |step| {
		let output_bytes = output_storage::estimated_bytes(program.ssa())?;
		let program_bytes = program
			.resources()
			.ir_bytes
			.checked_add(program.resources().source_bytes)
			.and_then(|n| n.checked_add(output_bytes))
			.ok_or(Error::Overflow)?;
		let program_storage = env.resources.reserve(program_bytes)?;
		let remaining = env
			.resources
			.memory_budget()
			.bytes()
			.saturating_sub(env.resources.allocated_bytes());
		// Reserve all simultaneous scratch before either VM replay.
		let slice = remaining / 4;
		let vm_storage = env.resources.reserve(slice)?;
		let region_storage = env.resources.reserve(slice)?;
		let payload_storage = env.resources.reserve(slice)?;
		let output_storage = env.resources.reserve(slice)?;
		let limits = InterpreterLimits {
			storage_bytes: slice.min(InterpreterLimits::default().storage_bytes),
		};
		let plan = program
			.try_coherent_region_with_limits(limits, ProgramLimits, slice)?
			.plan()?;
		collective_admission::admit(&plan, step.ranks(), slice)?;
		let output = coherent_output(&program, limits)?;
		step.require_equal(&collective_payload::encode(&plan, slice)?);
		step.require_equal(&crate::domain::output_storage::encode(&output, slice)?);
		drop(output_storage);
		drop(payload_storage);
		drop(vm_storage);
		let admission = env.resources.admit_plan(plan)?;
		step.commit(admission, |admission, id| {
			let inner = admission.materialize(env.comm)?;
			drop(region_storage);
			Ok(CollectivePreparedProgram {
				inner,
				program,
				output,
				output_bytes,
				program_storage,
				environment: env,
				id,
			})
		})
	})
}

/// Today: `begin` + 22 `agree` + 4 `node_peak` (each 2 agreements and one
/// broadcast per rank) + `equal(payload)` + `compiled_equal` (7 `equal`s, then one
/// `equal` per compiled event in each direction). Here: two phases. Phase 1 is the
/// CPU constructor (`matching_lcu.rs:243-325`) nearly line for line; the node
/// check needs the maximum peak over ranks, so it is the second phase.
///
/// # Errors
/// This rank's admission error, or a rejection.
pub fn prepare_matching_lcu<'env, 'c>(
	env: &'env CollectiveEnvironment<'c>,
	terms: Vec<(Complex64, Child<'env, 'c>)>,
	selectors: Vec<usize>,
	limits: MatchingLcuLimits,
) -> qsvt::Result<PreparedMatchingLcu<'env, 'c>> {
	let children: Vec<Sequence> = terms.iter().map(|(_, c)| c.id()).collect();
	env.comm
		.step(Operation::PrepareMatchingLcu, &children, |step| {
			// ---- phase 1: local admission
			let parts = step.ranks();
			let first = terms
				.first()
				.ok_or(Error::Value("empty native matching LCU"))?;
			let count = first.1.num_qubits();
			let width = first.1.targets().len();
			selector_shape(count, width, selectors.len())?;
			if terms.len() > limits.plan.max_terms {
				return Err(Error::Value("weighted matching term count").into());
			}
			let metadata_work = constructor_metadata_work(terms.len(), count.get(), parts, limits)?;
			let bytes = input_bytes(
				&terms,
				&selectors,
				width,
				size_of::<PreparedMatchingLcu<'_, '_>>(),
			)?;
			let mut metadata = env.resources.reserve(bytes)?;
			let mut plan_storage = env.resources.reserve(limits.plan.max_bytes)?;
			let payload = frame(&terms, &selectors, limits)?;
			metadata.resize(add(bytes, payload.capacity())?)?;
			let mut peak = checked_peak(&env.resources, limits, parts)?;
			step.require_equal(&payload);
			drop(payload);
			let targets = mapping(first.1.targets(), &selectors, count)?;
			metadata.resize(add(bytes, mul(targets.capacity(), size_of::<usize>())?)?)?;
			peak = peak.max(checked_peak(&env.resources, limits, parts)?);
			let mut descriptors = Vec::with_capacity(terms.len());
			for (weight, child) in &terms {
				if !std::ptr::eq(child.environment(), env)
					|| child.num_qubits() != count
					|| child.targets() != first.1.targets()
				{
					return Err(Error::Value("weighted matching child owner/layout").into());
				}
				descriptors.push((
					*weight,
					EncodingDescriptor::from_matching_header(child.header())?,
				));
			}
			let mut plan_limits = limits.plan;
			plan_limits.max_compile_work = plan_limits.max_compile_work.min(
				limits
					.max_constructor_work
					.checked_sub(metadata_work)
					.ok_or(Error::Overflow)?,
			);
			let plan = LcuPlan::new(descriptors, plan_limits)?;
			let constructor_work = add(metadata_work, plan.resources().compile_work)?;
			if selectors.len() != plan.selector_qubits() {
				return Err(Error::Value("weighted matching selector count").into());
			}
			step.require_equal(&plan.compiled_stream(&targets)?);
			plan_storage.resize(plan.retained_bytes()?)?;
			let executor = ReplayGateExecutor::with_resources(&env.resources, count)?;
			metadata.resize(add(
				add(
					mul(terms.capacity(), size_of::<(Complex64, Child<'_, '_>)>())?,
					mul(targets.capacity(), size_of::<usize>())?,
				)?,
				add(size_of::<PreparedMatchingLcu<'_, '_>>(), STACK_ALLOWANCE)?,
			)?)?;
			peak = peak.max(checked_peak(&env.resources, limits, parts)?);

			// ---- phase boundary: one agreement, which also reduces the peak to its maximum
			let node_peak = step.agree_max(peak)?;

			// ---- phase 2: a check on a value every rank now shares
			fault_between_phases()?; // SCENARIO HOOK: issue #2's local `?` after an agreement
			node_admission(node_peak, limits)?;

			step.commit((), move |(), id| {
				Ok(PreparedMatchingLcu {
					environment: env,
					terms,
					plan,
					targets,
					count,
					executor,
					metadata,
					plan_storage,
					limits,
					id,
					constructor_work,
				})
			})
		})
}

/// A `&mut self` call site: admission reads the register, the effect mutates it.
/// One closure, so the shared borrow ends before the mutable one starts.
///
/// # Errors
/// This rank's admission error, or a rejection.
pub fn project(
	register: &mut CollectiveRegister<'_, '_>,
	qubit: usize,
	outcome: bool,
) -> Result<()> {
	let env = register.environment;
	env.comm.step(Operation::Project, &[register.id], |step| {
		step.require_equal(&[qubit.to_le_bytes(), usize::from(outcome).to_le_bytes()].concat());
		let qubit = register.inner.check_qubit(qubit)?;
		step.commit(qubit, |qubit, _| {
			apply_qubit_projector(register.inner.pin(), qubit, i32::from(outcome), env.comm)
		})
	})
}
