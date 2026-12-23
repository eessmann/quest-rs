//! A prepared weighted sum of matchings: one owner for both execution contexts.
//!
//! PREP and the selector metadata are small and replicated on every rank; each matching
//! keeps its own shard and native scratch state.
use super::{
	Result,
	matching::MatchingContext,
	replay_native::ReplayGateExecutor,
	source_transform::{
		Controls, ExecutionEnvelope, ExecutionLimits, PreparedSource, RoutingTelemetry,
		part::{Admission, Part, PartRegister, word},
		rollup,
	},
};
use crate::{
	Complex64, Environment, Error, QubitCount, RegisterDeployment,
	collective::{CommonInput, Effect, Operation, Sequence},
	environment::RuntimeResources,
	preparation::{Measured, Retained, RunToken, Stamp},
	values::reserve_vec,
};
use quest_qsvt::{
	Canonical, EncodingDescriptor,
	portfolio::{LcuPlan, LcuPlanLimits, LcuStep},
};

/// What a weighted sum may be compiled from, and what one standalone apply may use.
#[derive(Debug, Clone, Copy, Default)]
pub struct MatchingLcuLimits {
	/// The selector plan. Its byte ceiling is reserved whole while PREP compiles, then
	/// reduced to what the plan retains, so a budget below the ceiling rejects.
	pub plan: LcuPlanLimits,
	pub execution: ExecutionLimits,
}
impl MatchingLcuLimits {
	fn encode(&self, sink: &mut CommonInput<'_>) {
		let plan = self.plan;
		for value in [
			plan.max_terms,
			plan.max_bytes,
			plan.max_compile_work,
			plan.max_primitives,
			plan.preparation.max_dimension,
			plan.preparation.max_bytes,
			plan.preparation.max_compile_work,
			plan.preparation.max_gates,
		] {
			sink.write_bytes(&word(value).to_le_bytes());
		}
		self.execution.encode(sink);
	}
}
impl Retained for LcuPlan {
	fn retained_bytes(&self) -> crate::Result<usize> {
		self.retained_bytes().map_err(|_| Error::Overflow)
	}
}
/// The matchings' targets then the selectors: a measured entry of its own, charged
/// before its allocation.
fn mapped_targets<'env>(
	resources: &'env RuntimeResources,
	matching: &[usize],
	selectors: &[usize],
	count: QubitCount,
) -> crate::Result<Measured<'env, Vec<usize>>> {
	let length = matching
		.len()
		.checked_add(selectors.len())
		.ok_or(Error::Overflow)?;
	let bytes = length
		.checked_mul(size_of::<usize>())
		.ok_or(Error::Overflow)?;
	Measured::new(resources, bytes, || {
		let mut out = reserve_vec(length)?;
		out.extend_from_slice(matching);
		out.extend_from_slice(selectors);
		let mut mask = 0usize;
		for &target in &out {
			let bit = super::matching::bit(target)?;
			if target >= count.get() || mask & bit != 0 {
				return Err(Error::Value("weighted matching target overlap/width"));
			}
			mask |= bit;
		}
		Ok(out)
	})
}

/// The weighted sum of matchings over one execution context: a prepared source.
///
/// Every supplied matching is retained with its native scratch state. One of weight
/// zero is validated and charged but never queried. The matchings share the sum's
/// environment, register width and matching targets.
pub struct PreparedMatchingLcu<'env, C: MatchingContext + 'env> {
	environment: &'env C,
	terms: Measured<'env, Vec<(Complex64, C::Matching<'env>)>>,
	plan: Measured<'env, LcuPlan>,
	targets: Measured<'env, Vec<usize>>,
	count: QubitCount,
	executor: ReplayGateExecutor<'env, C>,
	stamp: Stamp<'env>,
	limits: ExecutionLimits,
	id: Sequence,
}
/// Each surviving matching's admission, by its position in the plan's selection.
pub struct MatchingLcuAdmission<'env, A> {
	adjoint: bool,
	controls: Controls,
	matchings: Measured<'env, Vec<Option<A>>>,
}
impl<'env, C: MatchingContext> PreparedMatchingLcu<'env, C> {
	/// One collective step: the raw input and the compiled plan are common inputs, and
	/// the most loaded rank's peak must fit its node.
	fn prepare(
		environment: &'env C,
		terms: Vec<(Complex64, C::Matching<'env>)>,
		selectors: Vec<usize>,
		limits: MatchingLcuLimits,
	) -> Result<Self> {
		let resources = environment.resources();
		// Held out here: a matching may own collective resources, whose drop would open a
		// step during this one's admission.
		let mut consumed = Some(terms);
		environment.step(Operation::PrepareMatchingLcu, &[], |step| {
			let terms = consumed.as_ref().ok_or(MISSING_TERMS)?;
			step.require_equal_with(|sink| {
				sink.write_bytes(&word(terms.len()).to_le_bytes());
				for (weight, matching) in terms {
					for word in [
						weight.re.to_bits(),
						weight.im.to_bits(),
						matching.identity().get(),
					] {
						sink.write_bytes(&word.to_le_bytes());
					}
				}
				for &selector in &selectors {
					sink.write_bytes(&word(selector).to_le_bytes());
				}
				limits.encode(sink);
			});
			let (_, first) = terms
				.first()
				.ok_or(Error::Value("empty native matching LCU"))?;
			if terms.len() > limits.plan.max_terms {
				return Err(Error::Value("weighted matching term count").into());
			}
			let count = first.num_qubits();
			let stamp = Stamp::state_vector(resources, count.get());
			for (_, matching) in terms {
				stamp.covers(matching.stamp())?;
				if matching.targets() != first.targets() {
					return Err(Error::Value("weighted matching layouts differ").into());
				}
			}
			let targets = mapped_targets(resources, first.targets(), &selectors, count)?;
			let charge = Measured::charge(resources, terms)?;
			let mut compile_peak = 0;
			let plan = Measured::new(resources, limits.plan.max_bytes, || -> Result<_> {
				compile_peak = resources.allocated_bytes();
				let mut descriptors = reserve_vec(terms.len())?;
				for (weight, matching) in terms {
					descriptors.push((*weight, matching.descriptor().clone()));
				}
				Ok(LcuPlan::new(descriptors, limits.plan)?)
			})?;
			if selectors.len() != plan.selector_qubits() {
				return Err(Error::Value("weighted matching selector count").into());
			}
			drop(selectors);
			step.require_equal_with(|sink| {
				plan.encode(&mut |bytes: &[u8]| sink.write_bytes(bytes));
			});
			let executor = ReplayGateExecutor::prepare_locally(environment, count)?;
			let node_peak = step.agree_max(compile_peak.max(resources.allocated_bytes()))?;
			environment
				.placement()
				.admit_node_peak(node_peak, step.ranks())?;
			step.commit(
				(charge, plan, targets, executor, stamp),
				|(charge, plan, targets, executor, stamp), effect| {
					Ok(Self {
						environment,
						terms: Measured::holding(consumed.take().ok_or(MISSING_TERMS)?, charge),
						plan,
						targets,
						count,
						executor,
						stamp,
						limits: limits.execution,
						id: effect.sequence(),
					})
				},
			)
		})
	}
	/// The compiled selector plan; matching records stay in their own owners.
	#[must_use]
	pub fn plan(&self) -> &LcuPlan {
		&self.plan
	}
}
const MISSING_TERMS: super::Error =
	super::Error::Runtime(Error::Value("the weighted matchings moved"));

impl Environment {
	/// Prepare a complete weighted matching unitary. All matchings must share this
	/// environment, complete register width and physical matching targets.
	/// # Errors
	/// Rejects incompatible matchings, maps, weights and simultaneous live budgets.
	pub fn prepare_matching_lcu<'env>(
		&'env self,
		terms: Vec<(Complex64, super::matching::PreparedMatching<'env>)>,
		selectors: Vec<usize>,
		limits: MatchingLcuLimits,
	) -> Result<PreparedMatchingLcu<'env, Self>> {
		PreparedMatchingLcu::prepare(self, terms, selectors, limits)
	}
}
#[cfg(all(feature = "mpi", quest_native_mpi))]
impl<'comm, 'runtime> crate::collective::CollectiveEnvironment<'comm, 'runtime> {
	/// Prepare a complete weighted matching unitary from matchings in the same order on
	/// every rank: one collective step.
	/// # Errors
	/// A rejection: incompatible matchings, maps, weights or budgets on any rank, or
	/// inputs that differ between ranks.
	pub fn prepare_matching_lcu<'env>(
		&'env self,
		terms: Vec<(
			Complex64,
			super::matching::collective::PreparedMatching<'env, 'comm, 'runtime>,
		)>,
		selectors: Vec<usize>,
		limits: MatchingLcuLimits,
	) -> Result<PreparedMatchingLcu<'env, Self>> {
		PreparedMatchingLcu::prepare(self, terms, selectors, limits)
	}
}
impl<'env, C: MatchingContext> PreparedSource<'env> for PreparedMatchingLcu<'env, C> {
	fn num_qubits(&self) -> QubitCount {
		self.count
	}
	fn targets(&self) -> &[usize] {
		&self.targets
	}
	fn descriptor(&self) -> &EncodingDescriptor {
		self.plan.descriptor()
	}
	fn retained_bytes(&self) -> Result<usize> {
		let own = [
			self.terms.bytes(),
			self.plan.bytes(),
			self.targets.bytes(),
			self.executor.retained_bytes(),
		];
		let matchings = self
			.terms
			.iter()
			.map(|(_, matching)| matching.retained_bytes());
		own.into_iter()
			.map(Ok)
			.chain(matchings)
			.try_fold(0_usize, |sum, bytes| {
				Ok(sum.checked_add(bytes?).ok_or(Error::Overflow)?)
			})
	}
}
impl<C: MatchingContext> PreparedMatchingLcu<'_, C> {
	/// The supplied term a selected matching came from.
	fn original(&self, selected: usize) -> crate::Result<usize> {
		self.plan
			.surviving_indices()
			.get(selected)
			.copied()
			.ok_or(MISSING_MATCHING)
	}
}
const MISSING_MATCHING: Error = Error::Value("weighted matching index");

impl<'env, C: MatchingContext> Part<'env> for PreparedMatchingLcu<'env, C> {
	type Context = C;
	type Admitted = MatchingLcuAdmission<'env, <C::Matching<'env> as Part<'env>>::Admitted>;
	const ADMIT: Operation = Operation::MatchingLcuAdmit;
	const APPLY: Operation = Operation::MatchingLcuApply;

	fn context(&self) -> &'env C {
		self.environment
	}
	fn stamp(&self) -> &Stamp<'env> {
		&self.stamp
	}
	fn identity(&self) -> Sequence {
		self.id
	}
	fn limits(&self) -> &ExecutionLimits {
		&self.limits
	}
	fn admit_locally(
		&self,
		deployment: RegisterDeployment,
		adjoint: bool,
		controls: Controls,
	) -> Result<Admission<Self::Admitted>> {
		let selected = self.plan.surviving_indices().len();
		let bytes = selected
			.checked_mul(size_of::<Option<<C::Matching<'env> as Part<'env>>::Admitted>>())
			.ok_or(Error::Overflow)?;
		let mut matchings = Measured::new(self.environment.resources(), bytes, || {
			let mut matchings = reserve_vec(selected)?;
			matchings.resize_with(selected, || None);
			Ok::<_, Error>(matchings)
		})?;
		let rollup = rollup(deployment.nodes())?;
		let mut envelope = ExecutionEnvelope::default();
		self.plan.visit_mapped_steps(
			&self.targets,
			controls.mask(),
			controls.value(),
			adjoint,
			|step| -> Result<()> {
				let part = match step {
					LcuStep::Gate(gate) => self.executor.admit_gate(deployment, gate)?,
					LcuStep::Child {
						index,
						adjoint,
						control_mask,
						control_value,
					} => {
						let (_, matching) = self
							.terms
							.get(self.original(index)?)
							.ok_or(MISSING_MATCHING)?;
						let admission = matching.admit_locally(
							deployment,
							adjoint,
							Controls::new(control_mask, control_value)?,
						)?;
						*matchings.scratch().get_mut(index).ok_or(MISSING_MATCHING)? =
							Some(admission.admitted);
						admission.envelope.then(rollup)?
					}
				};
				envelope = envelope.then(part)?;
				Ok(())
			},
		)?;
		Ok(Admission {
			envelope,
			admitted: MatchingLcuAdmission {
				adjoint,
				controls,
				matchings,
			},
		})
	}
	fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, C>,
		token: &RunToken<'_>,
		register: &mut PartRegister<'r, 'env, Self>,
		admitted: &Self::Admitted,
	) -> Result<RoutingTelemetry>
	where
		C: 'r,
	{
		let Self {
			terms,
			plan,
			targets,
			executor,
			..
		} = self;
		let terms = terms.scratch();
		let mut telemetry = RoutingTelemetry::default();
		plan.visit_mapped_steps(
			targets,
			admitted.controls.mask(),
			admitted.controls.value(),
			admitted.adjoint,
			|step| -> Result<()> {
				match step {
					LcuStep::Gate(gate) => {
						executor.apply_gate(token, effect.register(register), gate)?;
					}
					LcuStep::Child { index, .. } => {
						let original = plan
							.surviving_indices()
							.get(index)
							.ok_or(MISSING_MATCHING)?;
						let (_, matching) = terms.get_mut(*original).ok_or(MISSING_MATCHING)?;
						let admitted = admitted
							.matchings
							.get(index)
							.and_then(Option::as_ref)
							.ok_or(MISSING_MATCHING)?;
						telemetry.part(matching.apply_admitted(effect, token, register, admitted)?);
					}
				}
				Ok(())
			},
		)?;
		Ok(telemetry)
	}
}
