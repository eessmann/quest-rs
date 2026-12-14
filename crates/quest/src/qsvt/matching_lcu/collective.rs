//! Collective weighted matching: one two-phase preparation step, and executions
//! whose child unitaries run as their own steps.
use super::telemetry::RoutingTelemetry;
use super::{
	Complex64, EncodingDescriptor, Error, LcuPlan, LcuStep, MatchingLcuLimits,
	MatchingLcuResources, QubitCount, ReplayGateExecutor, ReplayKind, Reservation, Result,
	STACK_ALLOWANCE, add, admit_cost, checked_peak, constructor_metadata_work, input_bytes,
	mapped_targets, mul, reserve_vec, selector_shape,
};
use crate::collective::{
	CollectiveEnvironment, CollectiveRegister, ExecutionContext, Operation, Sequence, Step,
};
use crate::qsvt::matching::collective::PreparedMatching as Child;
use crate::{environment::RuntimeResources, preparation::Measured};

fn word(n: usize) -> crate::Result<u64> {
	u64::try_from(n).map_err(|_| Error::Overflow)
}
/// The raw input as one common-input frame: a measured entry of its own, charged at
/// its exact encoded length before it is allocated.
fn frame<'env>(
	resources: &'env RuntimeResources,
	terms: &[(Complex64, Child<'_, '_, '_>)],
	selectors: &[usize],
	limits: MatchingLcuLimits,
) -> Result<Measured<'env, Vec<u8>>> {
	// Seventeen limit words and the selectors, then per term its weight, widths,
	// ten header words and its targets.
	let words = terms
		.iter()
		.try_fold(add(17, selectors.len())?, |sum, (_, source)| {
			add(sum, add(14, source.targets().len())?)
		})?;
	let bytes = mul(words, size_of::<u64>())?;
	Ok(Measured::new(resources, bytes, || {
		encode_frame(terms, selectors, limits, bytes)
	})?)
}
fn encode_frame(
	terms: &[(Complex64, Child<'_, '_, '_>)],
	selectors: &[usize],
	limits: MatchingLcuLimits,
	bytes: usize,
) -> crate::Result<Vec<u8>> {
	let mut out = reserve_vec(bytes)?;
	let mut push = |n: u64| out.extend_from_slice(&n.to_le_bytes());
	for n in [
		terms.len(),
		selectors.len(),
		limits.plan.max_terms,
		limits.plan.max_bytes,
		limits.plan.max_compile_work,
		limits.plan.max_primitives,
		limits.plan.preparation.max_dimension,
		limits.plan.preparation.max_bytes,
		limits.plan.preparation.max_compile_work,
		limits.plan.preparation.max_gates,
		limits.max_local_bytes,
		limits.max_constructor_work,
		limits.max_rank_work,
		limits.max_aggregate_work,
		limits.max_native_dispatches,
		limits.max_application_bytes,
		limits.max_control_calls,
	] {
		push(word(n)?);
	}
	for &n in selectors {
		push(word(n)?);
	}
	for (weight, source) in terms {
		push(weight.re.to_bits());
		push(weight.im.to_bits());
		let count = source.num_qubits();
		let targets = source.targets();
		for n in [count.get(), targets.len()] {
			push(word(n)?);
		}
		let header = source
			.shard()
			.header()
			.to_words()
			.map_err(|_| Error::Overflow)?;
		for n in header {
			push(n);
		}
		for &n in targets {
			push(word(n)?);
		}
	}
	Ok(out)
}
fn step_words(step: LcuStep) -> crate::Result<[u64; 6]> {
	Ok(match step {
		LcuStep::Gate(gate) => {
			let (kind, angle) = match gate.kind {
				ReplayKind::H => (0, 0),
				ReplayKind::X => (1, 0),
				ReplayKind::Ry(a) => (2, a.to_bits()),
				ReplayKind::Phase(a) => (3, a.to_bits()),
			};
			[
				kind,
				angle,
				gate.target.map_or(Ok(u64::MAX), word)?,
				word(gate.control_mask)?,
				word(gate.control_value)?,
				0,
			]
		}
		LcuStep::Child {
			index,
			adjoint,
			control_mask,
			control_value,
		} => [
			4,
			word(index)?,
			u64::from(adjoint),
			word(control_mask)?,
			word(control_value)?,
			0,
		],
	})
}
/// Both immutable compiled streams are a common input: validated locally first, then
/// streamed into one digest with their counts and scalar identities.
fn compiled_digest(
	step: &mut Step<'_, CollectiveEnvironment<'_, '_>>,
	plan: &LcuPlan,
	targets: &[usize],
) -> Result<()> {
	plan.descriptor().validate()?;
	let mut counts = [0usize; 2];
	for (count, adjoint) in counts.iter_mut().zip([false, true]) {
		plan.visit_mapped_steps(targets, 0, 0, adjoint, |event| -> Result<()> {
			step_words(event)?;
			*count = add(*count, 1)?;
			Ok(())
		})?;
	}
	for n in [
		word(counts[0])?,
		word(counts[1])?,
		plan.descriptor().normalization.to_bits(),
		plan.preparation().norm().to_bits(),
		plan.resources().normalization_roundoff.to_bits(),
		plan.descriptor().source_identity,
		plan.descriptor().construction_identity,
	] {
		step.require_equal(&n.to_le_bytes());
	}
	step.require_equal_with(|sink| -> Result<()> {
		for adjoint in [false, true] {
			plan.visit_mapped_steps(targets, 0, 0, adjoint, |event| -> Result<()> {
				for word in step_words(event)? {
					sink.write_bytes(&word.to_le_bytes());
				}
				Ok(())
			})?;
		}
		Ok(())
	})
}
/// Owns K independently guarded local native scratch partitions and immutable child shards.
///
/// All ranks construct/admit/apply in the same order. The register and communicator
/// remain borrowed from the original collective environment.
pub struct PreparedMatchingLcu<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	terms: Vec<(Complex64, Child<'env, 'comm, 'runtime>)>,
	plan: LcuPlan,
	targets: Measured<'env, Vec<usize>>,
	count: QubitCount,
	executor: ReplayGateExecutor<'env>,
	metadata: Reservation<'env>,
	plan_storage: Reservation<'env>,
	limits: MatchingLcuLimits,
	id: Sequence,
	constructor_work: usize,
	last_apply_telemetry: Option<RoutingTelemetry>,
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Collectively freeze complete child order, raw weights, layout and limits
	/// before plan compilation. The entire declared plan ceiling is reserved during
	/// compilation, then reconciled to retained capacities.
	///
	/// One step of two phases. The first is the local constructor, with the raw input
	/// and both compiled streams as common inputs. The node check needs every rank's
	/// peak, so one maximum agreement ends it; the commit point follows.
	/// # Errors
	/// Rejects any rank's input/owner/allocation/budget failure before native mutation.
	#[allow(
		clippy::too_many_lines,
		reason = "the ordered admission keeps every reservation and common input visible"
	)]
	pub fn prepare_matching_lcu<'env>(
		&'env self,
		terms: Vec<(Complex64, Child<'env, 'comm, 'runtime>)>,
		selectors: Vec<usize>,
		limits: MatchingLcuLimits,
	) -> Result<PreparedMatchingLcu<'env, 'comm, 'runtime>> {
		let placement = self.node_placement();
		self.step(Operation::PrepareMatchingLcu, &[], |step| {
			// ---- phase 1: local admission, with common inputs and a running peak
			let parts = step.ranks();
			let first = terms
				.first()
				.ok_or(Error::Value("empty native matching LCU"))?;
			if terms.len() > limits.plan.max_terms {
				return Err(Error::Value("weighted matching term count").into());
			}
			let count = first.1.num_qubits();
			let width = first.1.targets().len();
			selector_shape(count, width, selectors.len())?;
			for (_, child) in &terms {
				step.require_equal(&child.identity().get().to_le_bytes());
			}
			let metadata_work = constructor_metadata_work(terms.len(), count.get(), parts, limits)?;
			let bytes = input_bytes(
				&terms,
				&selectors,
				width,
				size_of::<PreparedMatchingLcu<'_, '_, '_>>(),
			)?;
			let mut metadata = self.resources.reserve(bytes)?;
			let mut plan_storage = self.resources.reserve(limits.plan.max_bytes)?;
			let payload = frame(&self.resources, &terms, &selectors, limits)?;
			let mut peak = checked_peak(&self.resources, limits)?;
			step.require_equal(&payload);
			drop(payload);
			let targets = mapped_targets(&self.resources, first.1.targets(), &selectors, count)?;
			peak = peak.max(checked_peak(&self.resources, limits)?);
			let mut descriptors = reserve_vec(terms.len())?;
			for (weight, child) in &terms {
				if !std::ptr::eq(child.environment(), self)
					|| child.num_qubits() != count
					|| child.targets() != first.1.targets()
				{
					return Err(Error::Value("weighted matching child owner/layout").into());
				}
				descriptors.push((
					*weight,
					EncodingDescriptor::from_matching_header(child.shard().header())?,
				));
			}
			let mut plan_limits = limits.plan;
			plan_limits.max_compile_work = limits
				.max_constructor_work
				.checked_sub(metadata_work)
				.ok_or(Error::Overflow)?
				.min(plan_limits.max_compile_work);
			let plan = LcuPlan::new(descriptors, plan_limits)?;
			let constructor_work = add(metadata_work, plan.resources().compile_work)?;
			if selectors.len() != plan.selector_qubits() {
				return Err(Error::Value("weighted matching selector count").into());
			}
			drop(selectors);
			compiled_digest(step, &plan, &targets)?;
			plan_storage.shrink_to(plan.retained_bytes()?)?;
			let executor = ReplayGateExecutor::with_resources(&self.resources, count)?;
			metadata.shrink_to(add(
				mul(
					terms.capacity(),
					size_of::<(Complex64, Child<'_, '_, '_>)>(),
				)?,
				add(
					size_of::<PreparedMatchingLcu<'_, '_, '_>>(),
					STACK_ALLOWANCE,
				)?,
			)?)?;
			peak = peak.max(checked_peak(&self.resources, limits)?);

			// ---- phase boundary: one agreement, which also reduces the peak to its maximum
			let node_peak = step.agree_max(peak)?;

			// ---- phase 2: a check on a value every rank now shares
			placement.admit_node_peak(node_peak, parts)?;
			step.commit((), |(), effect| {
				Ok(PreparedMatchingLcu {
					environment: self,
					terms,
					plan,
					targets,
					count,
					executor,
					metadata,
					plan_storage,
					limits,
					id: effect.sequence(),
					constructor_work,
					last_apply_telemetry: None,
				})
			})
		})
	}
}
impl<'env, 'comm, 'runtime> PreparedMatchingLcu<'env, 'comm, 'runtime> {
	/// Local routing facts from the most recent apply attempt, only after full success.
	/// Every apply clears this before admission; standalone `admit_apply` leaves it
	/// unchanged. Constructor, PREP, native internal and MPI protocol traffic are excluded.
	#[must_use]
	pub const fn last_apply_telemetry(&self) -> Option<RoutingTelemetry> {
		self.last_apply_telemetry
	}
	pub(crate) const fn environment(&self) -> &'env CollectiveEnvironment<'comm, 'runtime> {
		self.environment
	}
	pub(crate) const fn num_qubits(&self) -> QubitCount {
		self.count
	}
	/// The sequence number of the step that prepared this unitary.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
	#[must_use]
	pub const fn plan(&self) -> &LcuPlan {
		&self.plan
	}
	/// Maximum-rank composition metadata/PREP work; prior source/child phases are separate.
	#[must_use]
	pub const fn composition_compile_work(&self) -> usize {
		self.constructor_work
	}
	#[must_use]
	pub fn targets(&self) -> &[usize] {
		&self.targets
	}
	/// Metadata, PREP, target and executor charges: the wrapper's own Rust capacities.
	fn wrapper_bytes(&self) -> Result<usize> {
		Ok(add(
			add(self.metadata.bytes(), self.plan_storage.bytes())?,
			add(self.targets.bytes(), self.executor.retained_bytes())?,
		)?)
	}
	/// Owned reservation model, with native allowances distinct from actual Rust capacities.
	/// # Errors
	/// Rejects count overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		let base = self.wrapper_bytes()?;
		self.terms
			.iter()
			.try_fold(base, |sum, (_, c)| Ok(add(sum, c.retained_bytes()?)?))
	}
	/// MPI-free complete validation/cost pass. Callers agree its caught result before child lanes.
	pub(crate) fn validate_apply_locally(
		&self,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<MatchingLcuResources> {
		if !std::ptr::eq(register.environment, self.environment)
			|| register.num_qubits() != self.count
		{
			return Err(Error::Value("weighted matching register owner/width").into());
		}
		let parts = register.deployment().nodes();
		let peak = checked_peak(&self.environment.resources, self.limits)?;
		let local = register.deployment().local_amplitudes();

		let initial = (|| -> Result<_> {
			Ok(MatchingLcuResources {
				managed_rank_peak_bytes: peak,
				child_native_state_payload_bytes: mul(
					self.terms.len(),
					mul(local, size_of::<Complex64>())?,
				)?,
				child_native_accounted_bytes: self
					.terms
					.iter()
					.try_fold(0, |sum, (_, c)| add(sum, c.native_accounted_bytes()))?,
				wrapper_accounted_rust_bytes: self.wrapper_bytes()?,
				// Parent agreements/frames plus child entry node/equality frames, modeled call ceiling.
				control_calls: mul(256, mul(parts, add(self.terms.len(), 1)?)?)?,
				..MatchingLcuResources::default()
			})
		})()?;
		let mut r = initial;
		self.plan.visit_mapped_steps(
			&self.targets,
			mask,
			value,
			adjoint,
			|step| -> Result<()> {
				match step {
					LcuStep::Gate(gate) => {
						self.executor.validate(&register.inner, gate)?;
						r.gate(gate, self.count.get(), local)?;
					}
					LcuStep::Child {
						index,
						control_mask,
						control_value,
						..
					} => {
						let original = *self
							.plan
							.surviving_indices()
							.get(index)
							.ok_or(Error::Value("weighted matching child index"))?;
						r.child(
							self.terms
								.get(original)
								.ok_or(Error::Value("weighted matching original index"))?
								.1
								.validate_apply_locally(register, control_mask, control_value)?,
						)?;
					}
				}
				Ok(())
			},
		)?;
		r.aggregate_work = mul(parts, r.maximum_rank_work)?;
		Ok(admit_cost(r, self.limits)?)
	}

	/// Complete common preflight before PREP: one step for the parent's admission,
	/// then each child's own admission step, in the plan's common SELECT order.
	/// # Errors
	/// Rejects any rank's owner, mapping, live-capacity or execution budget mismatch.
	pub fn admit_apply(
		&self,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<MatchingLcuResources> {
		let placement = self.environment.node_placement();
		let (admitted, children) =
			self.environment
				.step(Operation::MatchingLcuAdmitApply, &[], |step| -> Result<_> {
					if !std::ptr::eq(register.environment, self.environment)
						|| register.num_qubits() != self.count
					{
						return Err(Error::Value("weighted matching register owner/width").into());
					}
					for word in [
						self.id.get(),
						register.identity().get(),
						u64::from(adjoint),
						word(mask)?,
						word(value)?,
					] {
						step.require_equal(&word.to_le_bytes());
					}
					let peak = checked_peak(&self.environment.resources, self.limits)?;
					let node_peak = step.agree_max(peak)?;
					placement.admit_node_peak(node_peak, step.ranks())?;
					let admitted = self.validate_apply_locally(register, adjoint, mask, value)?;
					let children = self.child_controls(mask, value)?;
					step.commit((admitted, children), |admitted, _| Ok(admitted))
				})?;
		for (child_mask, child_value, original) in children {
			self.terms
				.get(original)
				.ok_or(Error::Value("weighted matching child index"))?
				.1
				.admit_apply(register, adjoint, child_mask, child_value)?;
		}
		Ok(admitted)
	}
	/// Every surviving child's outer controls, in the plan's SELECT order.
	fn child_controls(&self, mask: usize, value: usize) -> Result<Vec<(usize, usize, usize)>> {
		let surviving = self.plan.surviving_indices();
		let mut controls = reserve_vec(surviving.len())?;
		for (index, &original) in surviving.iter().enumerate() {
			let mut child_mask = mask;
			let mut child_value = value;
			for (bit, &target) in self
				.targets
				.get(self.plan.child_width()..)
				.ok_or(Error::Value("weighted matching selector range"))?
				.iter()
				.enumerate()
			{
				let position = 1usize
					.checked_shl(u32::try_from(target).map_err(|_| Error::Overflow)?)
					.ok_or(Error::Overflow)?;
				child_mask |= position;
				if index & (1usize << bit) != 0 {
					child_value |= position;
				}
			}
			controls.push((child_mask, child_value, original));
		}
		Ok(controls)
	}
	/// Apply U or standalone U† with arbitrary spectator/failure/label states.
	/// Admission is recoverable before emission; every error or panic in the native
	/// effect aborts the MPI job. Each child unitary is a step nested in this
	/// step's native effect. Native internal wire/OS allocator overhead is unmeasured.
	/// # Errors
	/// Returns only complete preflight rejections; execution failures abort.
	pub fn apply(
		&mut self,
		register: &mut CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<MatchingLcuResources> {
		self.last_apply_telemetry = None;
		let admitted = self.admit_apply(register, adjoint, mask, value)?;
		let environment = self.environment;
		let terms = &mut self.terms;
		let executor = &mut self.executor;
		let plan = &self.plan;
		let targets = &self.targets;
		let identity = self.id;
		let telemetry =
			environment.step(Operation::MatchingLcuApply, &[], |step| -> Result<_> {
				for word in [
					identity.get(),
					register.identity().get(),
					u64::from(adjoint),
					word(mask)?,
					word(value)?,
				] {
					step.require_equal(&word.to_le_bytes());
				}
				step.commit((), |(), _| {
					let mut telemetry = RoutingTelemetry::default();
					plan.visit_mapped_steps(
						targets,
						mask,
						value,
						adjoint,
						|event| -> Result<()> {
							match event {
								LcuStep::Gate(gate) => {
									executor.apply(&mut register.inner, gate)?;
								}
								LcuStep::Child {
									index,
									adjoint,
									control_mask,
									control_value,
								} => {
									let original = *plan
										.surviving_indices()
										.get(index)
										.ok_or(Error::Value("weighted matching child index"))?;
									let child = &mut terms
										.get_mut(original)
										.ok_or(Error::Value("weighted matching source index"))?
										.1;
									child.apply(register, adjoint, control_mask, control_value)?;
									telemetry.child(child.last_statistics());
								}
							}
							Ok(())
						},
					)?;
					Ok::<_, crate::qsvt::Error>(telemetry)
				})
			})?;
		self.last_apply_telemetry = Some(telemetry);
		Ok(admitted)
	}
}
