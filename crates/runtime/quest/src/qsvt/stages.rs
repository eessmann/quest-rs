//! What one composite run applies: its lowered circuits, then their admitted and
//! prepared forms with the projections around them.
use super::{
	NativeDispatchReport, Result,
	continuation::Continuation,
	projection::{AdmittedProjection, PreparedProjection},
	reporting,
};
use crate::{
	collective::admission,
	environment::RuntimeResources,
	execution::{AdmittedPlan, PreparedRegion},
	native_admission::{admit_dense_partition, power},
	preparation::{NumericalRunToken, PreparationInputs, RegisterShape},
};
use quest_compile::{BoundRegion, RegionPlan};
use quest_qsvt::encoding::{Projection, ProjectionSpace};
use quest_qsvt::transform::ValidatedTransform;

/// A composite's lowered circuits, as they run.
pub struct Plans {
	main: RegionPlan,
	continuation: Option<RegionPlan>,
}
impl Plans {
	pub fn lower(
		transform: &ValidatedTransform,
		lower: impl Fn(&BoundRegion) -> crate::Result<RegionPlan>,
	) -> crate::Result<Self> {
		Ok(Self {
			main: lower(transform.main())?,
			continuation: transform.continuation().map(lower).transpose()?,
		})
	}
	pub fn iter(&self) -> impl Iterator<Item = &RegionPlan> {
		std::iter::once(&self.main).chain(&self.continuation)
	}
}

/// The parts of one run, in both of a composite's forms.
pub struct Stages<B, P> {
	pub main: P,
	pub continuation: Continuation<B, P>,
	pub input: B,
	pub output: B,
	pub dispatches: NativeDispatchReport,
}
/// Reserved, but with no native handle: a composite materializes after its commit point.
pub type AdmittedStages<'env> = Stages<AdmittedProjection<'env>, AdmittedPlan<'env>>;
pub type PreparedStages<'env> = Stages<PreparedProjection<'env>, PreparedRegion<'env>>;

impl<'env> AdmittedStages<'env> {
	/// The local partition's capacity comes first. Then every part is admitted over one
	/// fingerprint snapshot and against what the parts before it left. The main region's
	/// stamp must cover the continuation's: the run then admits once, at the root.
	pub fn admit(
		resources: &'env RuntimeResources,
		transform: &ValidatedTransform,
		plans: Plans,
		ranks: usize,
		inputs: &PreparationInputs,
		overlap: bool,
	) -> Result<Self> {
		admit_partition(
			transform,
			&plans,
			ranks,
			inputs.remaining_in(resources).available,
		)?;
		let main = resources.admit_plan(plans.main, &inputs.remaining_in(resources), None)?;
		let continuation = match (transform.bridge(), plans.continuation) {
			(Some(bridge), Some(plan)) => {
				let program = resources.admit_plan(plan, &inputs.remaining_in(resources), None)?;
				main.stamp().covers(program.stamp())?;
				Continuation::Projected {
					bridge: AdmittedProjection::new(resources, bridge)?,
					program,
				}
			}
			_ => Continuation::Direct,
		};
		let input = AdmittedProjection::new(resources, transform.input())?;
		let output = AdmittedProjection::new(resources, transform.output())?;
		let dispatches = dispatch_schedule(&main, &continuation, &input, &output, overlap)?;
		Ok(Self {
			main,
			continuation,
			input,
			output,
			dispatches,
		})
	}
	pub fn agree_matrix_pairs<S: ?Sized>(&self, step: &mut crate::collective::Step<'_, S>) {
		admission::agree_matrix_pairs(step, &self.main);
		if let Some(program) = self.continuation.program() {
			admission::agree_matrix_pairs(step, program);
		}
	}
	/// Transactional: a failure drops every native object made before it.
	pub fn materialize(self) -> Result<PreparedStages<'env>> {
		Ok(Stages {
			main: self.main.materialize()?,
			continuation: self.continuation.materialize()?,
			input: self.input.materialize()?,
			output: self.output.materialize()?,
			dispatches: self.dispatches,
		})
	}
}
impl<'env> PreparedStages<'env> {
	/// One run admission for the owner tree: the main region's stamp covers the
	/// continuation's, so its token serves both.
	pub fn admit_run(&self, register: RegisterShape<'_>) -> crate::Result<NumericalRunToken<'env>> {
		let current = self.main.stamp().environment().fingerprint()?;
		self.main.admit_run(register, &current)
	}
}
fn dispatch_schedule(
	main: &AdmittedPlan<'_>,
	continuation: &Continuation<AdmittedProjection<'_>, AdmittedPlan<'_>>,
	input: &AdmittedProjection<'_>,
	output: &AdmittedProjection<'_>,
	overlap: bool,
) -> crate::Result<NativeDispatchReport> {
	let count = |program: &AdmittedPlan<'_>| {
		let _scratch = program.dispatch_scratch()?;
		reporting::circuit(program.plan())
	};
	let circuit = count(main)?
		.checked_add(continuation.program().map(count).transpose()?.unwrap_or(0))
		.ok_or(crate::Error::Overflow)?;
	let projections = input
		.native_dispatches()
		.checked_add(output.native_dispatches())
		.and_then(|n| {
			n.checked_add(
				continuation
					.bridge()
					.map_or(0, AdmittedProjection::native_dispatches),
			)
		})
		.ok_or(crate::Error::Overflow)?;
	NativeDispatchReport::new(
		circuit,
		projections,
		overlap,
		continuation.bridge().is_some(),
	)
}
/// Whether each rank's partition can hold every dense operation of a run. Programs admit
/// their own circuits; the composite applies the same rule to its projections.
fn admit_partition(
	transform: &ValidatedTransform,
	plans: &Plans,
	ranks: usize,
	limit: usize,
) -> crate::Result<()> {
	let local = plans
		.main
		.num_qubits()
		.checked_sub(rank_bits(ranks)?)
		.ok_or(crate::Error::Value(
			"QSVT state has fewer amplitudes than ranks",
		))?;
	for plan in plans.iter() {
		admission::admit(plan, ranks, limit)?;
	}
	for projection in [
		Some(transform.input()),
		transform.bridge(),
		Some(transform.output()),
	]
	.into_iter()
	.flatten()
	{
		if is_dense(projection) {
			admit_dense_partition(power(local)?, projection.targets().len().max(1)).map_err(
				|_| {
					crate::Error::Value(
						"dense QSVT projection exceeds per-rank communication capacity; supply idle operand qubits",
					)
				},
			)?;
		}
	}
	Ok(())
}
/// Coordinates always use a projector or a diagonal. An admitted isometry uses a dense
/// canonical VV† even if its entries happen to be sparse.
const fn is_dense(projection: &Projection) -> bool {
	match projection.space() {
		ProjectionSpace::Left(space) => !space.is_coordinate_space(),
		ProjectionSpace::Right(space) => !space.is_coordinate_space(),
		ProjectionSpace::Joint { left, right } => {
			!left.is_coordinate_space() || !right.is_coordinate_space()
		}
	}
}
/// The number of qubits that select a rank. `QuEST` runs on a power of two ranks.
pub fn rank_bits(ranks: usize) -> crate::Result<usize> {
	ranks
		.checked_ilog2()
		.and_then(|bits| usize::try_from(bits).ok())
		.ok_or(crate::Error::Overflow)
}
