//! Shape C, lazy builder: each phase is a closure, values cross phases as returns.
use crate::domain::*;
use crate::protocol::Sequence;
use crate::sim::Operation;

/// # Errors
/// This rank's admission error, or a rejection.
pub fn state_vector<'e, 'c>(
	env: &'e CollectiveEnvironment<'c>,
	count: QubitCount,
) -> Result<CollectiveRegister<'e, 'c>> {
	env.comm
		.step_builder(Operation::StateVector, &[])
		.admit(|ctx| -> Result<_> {
			ctx.require_equal(&(count.get() as u64).to_le_bytes());
			if count.dimension() < ctx.ranks() {
				return Err(Error::Value(
					"distributed register requires at least one amplitude per rank",
				));
			}
			Register::admit_allocation(&env.resources, count)
		})
		.commit(|admission, id| {
			Ok(CollectiveRegister {
				inner: Register::allocate_admitted(admission, count, env.comm)?,
				environment: env,
				id,
			})
		})
}

/// # Errors
/// This rank's admission error, or a rejection.
pub fn prepare<'e, 'c>(
	env: &'e CollectiveEnvironment<'c>,
	program: Program,
) -> Result<CollectivePreparedProgram<'e, 'c>> {
	env.comm
		.step_builder(Operation::Prepare, &[])
		// `move`: the effect needs `program` by value, so admission must own it and hand it on.
		.admit(move |ctx| -> Result<_> {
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
			collective_admission::admit(&plan, ctx.ranks(), slice)?;
			let output = coherent_output(&program, limits)?;
			ctx.require_equal(&collective_payload::encode(&plan, slice)?);
			ctx.require_equal(&crate::domain::output_storage::encode(&output, slice)?);
			drop(output_storage);
			drop(payload_storage);
			drop(vm_storage);
			let admission = env.resources.admit_plan(plan)?;
			Ok((
				admission,
				region_storage,
				program_storage,
				output,
				output_bytes,
				program,
			))
		})
		.commit(
			|(admission, region_storage, program_storage, output, output_bytes, program), id| {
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
			},
		)
}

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
		.step_builder(Operation::PrepareMatchingLcu, &children)
		// ---- phase 1: local admission
		.admit(move |ctx| -> qsvt::Result<_> {
			let parts = ctx.ranks();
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
			ctx.require_equal(&payload);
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
			ctx.require_equal(&plan.compiled_stream(&targets)?);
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
			ctx.contribute_max(peak);
			Ok((
				terms,
				plan,
				targets,
				count,
				executor,
				metadata,
				plan_storage,
				constructor_work,
			))
		})
		// ---- phase 2: a check on the agreed maximum
		.then(|ctx, admitted| -> qsvt::Result<_> {
			fault_between_phases()?; // SCENARIO HOOK: issue #2's local `?` after an agreement
			node_admission(ctx.reduced_max(), limits)?;
			Ok(admitted)
		})
		.commit(
			move |(
				terms,
				plan,
				targets,
				count,
				executor,
				metadata,
				plan_storage,
				constructor_work,
			),
			      id| {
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
			},
		)
}

/// The naive version does not compile (see the `compile_fail` doctest in
/// `lib.rs`): the admission closure borrows `register.inner` shared, the effect
/// closure mutably, and both closures are alive inside the builder. The fix is to
/// thread the `&mut` through admission's return value.
///
/// # Errors
/// This rank's admission error, or a rejection.
pub fn project(
	register: &mut CollectiveRegister<'_, '_>,
	qubit: usize,
	outcome: bool,
) -> Result<()> {
	let env = register.environment;
	let id = register.id;
	let inner = &mut register.inner;
	env.comm
		.step_builder(Operation::Project, &[id])
		.admit(move |ctx| -> Result<_> {
			ctx.require_equal(&[qubit.to_le_bytes(), usize::from(outcome).to_le_bytes()].concat());
			let qubit = inner.check_qubit(qubit)?;
			Ok((qubit, inner))
		})
		.commit(|(qubit, inner), _| {
			apply_qubit_projector(inner.pin(), qubit, i32::from(outcome), env.comm)
		})
}
