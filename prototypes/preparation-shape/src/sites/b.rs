//! The three real preparations, rewritten against design B (walk twice through a ledger seam).
use crate::b_visitor::*;
use crate::domain::*;
use crate::step::step;
use std::collections::BTreeMap;

// ======================================================================
// 1. admit_plan → materialize → admit_run / run_admitted
// ======================================================================

pub enum PreparedOp {
	Gate { controls: NativeControls },
	Numerical { cache: Id<MatrixVariant> },
	Channel { cache: Id<KrausChannel> },
	Reset { cache: Id<ResetMap> },
	Measure { bit: usize },
	Oracle { body: u32 },
	Conditional { bit: usize, expected: bool, operation: Box<PreparedOp> },
}
/// The walk is a trait impl on a newtype, because a closure cannot be generic over `L`.
pub struct RegionWalk(pub RegionPlan);
impl Walk for RegionWalk {
	type Ops = Vec<PreparedOp>;
	fn walk<L: Ledger>(&self, ledger: &mut L) -> Result<Vec<PreparedOp>> {
		fn one<L: Ledger>(op: &Operation, ledger: &mut L) -> Result<PreparedOp> {
			ledger.fixed(64)?;
			Ok(match op {
				Operation::Gate { controls, .. } => PreparedOp::Gate { controls: NativeControls::with_capacity(controls.len())? },
				Operation::Numerical { matrix, controls, .. } => PreparedOp::Numerical {
					cache: ledger.request::<MatrixVariant>((matrix.clone(), profile(controls)))?,
				},
				Operation::Channel { kraus, .. } => PreparedOp::Channel { cache: ledger.request::<KrausChannel>(kraus.clone())? },
				Operation::Reset { .. } => PreparedOp::Reset { cache: ledger.request::<ResetMap>(())? },
				Operation::Measure { bit, .. } => PreparedOp::Measure { bit: *bit },
				Operation::Oracle { fragment, controls, .. } => PreparedOp::Oracle { body: ledger.oracle(fragment, &profile(controls))? },
				Operation::Conditional { bit, expected, operation } => PreparedOp::Conditional {
					bit: *bit,
					expected: *expected,
					operation: Box::new(one(operation, ledger)?),
				},
			})
		}
		ledger.fixed(self.0.num_bits + self.0.provenance_bytes)?;
		self.0.instructions.iter().map(|op| one(op, ledger)).collect()
	}
}

pub struct AdmittedPlan<'env> {
	plan: RegionWalk,
	estimate: Estimator,
	stamp: Stamp<'env>,
	reservation: Reservation<'env>,
}
/// Separate pure inputs: the fingerprint and the budget are two arguments.
pub fn admit_plan<'env>(resources: &'env RuntimeResources, plan: RegionPlan, fingerprint: &Fingerprint, available: usize) -> Result<AdmittedPlan<'env>> {
	let plan = RegionWalk(plan);
	let estimate = admit(&plan, fingerprint, available, resources.gpu)?;
	let reservation = resources.reserve(estimate.total)?;
	// The ledger has no "requires density" answer; the owner computes it by hand again.
	let density = plan.0.instructions.iter().any(|op| matches!(op, Operation::Channel { .. }));
	let stamp = Stamp::new(resources, plan.0.num_qubits, density, Some(*fingerprint));
	Ok(AdmittedPlan {
		plan,
		estimate,
		stamp,
		reservation,
	})
}
impl<'env> AdmittedPlan<'env> {
	pub fn estimate(&self) -> &Estimator {
		&self.estimate
	}
	pub fn materialize(self) -> Result<PreparedRegion<'env>> {
		let (pools, operations) = materialize(&self.plan, self.reservation.environment.gpu)?;
		Ok(PreparedRegion {
			pools,
			operations,
			stamp: self.stamp,
			reservation: self.reservation,
			plan: self.plan,
		})
	}
}
pub struct PreparedRegion<'env> {
	pools: Pools,
	operations: Vec<PreparedOp>,
	stamp: Stamp<'env>,
	reservation: Reservation<'env>,
	plan: RegionWalk,
}
impl<'env> PreparedRegion<'env> {
	pub fn retained_bytes(&self) -> usize {
		self.reservation.bytes()
	}
	/// The token carries the zeroed bits as its payload.
	pub fn run_admitted<K: RegisterKind>(&mut self, register: &mut Register<'env, K>, token: &mut RunToken<'_, Vec<bool>>) -> Result<()> {
		for op in &self.operations {
			execute(op, register, &mut token.payload, &self.pools)?;
		}
		Ok(())
	}
	pub fn run<K: RegisterKind>(&mut self, register: &mut Register<'env, K>) -> Result<()> {
		let bits = self.plan.0.num_bits;
		let shape = (register.resources(), register.num_qubits(), register.is_density());
		let current = register.resources().fingerprint_b()?;
		// `self.stamp.run(…)` borrows `self` shared while the body needs `self` mutably:
		// the stamp has to be moved out, or the body split by field. Here: by field.
		let Self { stamp, operations, pools, .. } = self;
		stamp.run(Some(shape), Some(&current), || Ok(vec![false; bits]), |mut token| {
			for op in operations.iter() {
				execute(op, register, &mut token.payload, pools)?;
			}
			Ok(())
		})?
	}
}
fn execute<K: RegisterKind>(op: &PreparedOp, register: &mut Register<'_, K>, bits: &mut [bool], pools: &Pools) -> Result<()> {
	match op {
		PreparedOp::Numerical { cache } => register.apply(&format!("applyCompMatr({} B)", pools.get(*cache)?.layout_bytes)),
		PreparedOp::Channel { cache } => register.apply(&format!("mixKrausMap({} B)", pools.get(*cache)?.layout_bytes)),
		PreparedOp::Reset { cache } => register.apply(&format!("reset({} B)", pools.get(*cache)?.layout_bytes)),
		PreparedOp::Measure { bit } => {
			bits[*bit] = true;
			register.apply("measure");
		}
		PreparedOp::Oracle { body } => register.apply(&format!("oracle {body}")),
		PreparedOp::Gate { .. } => register.apply("gate"),
		PreparedOp::Conditional { bit, expected, operation } => {
			if bits[*bit] == *expected {
				execute(operation, register, bits, pools)?;
			}
		}
	}
	Ok(())
}
pub trait FingerprintB {
	fn fingerprint_b(&self) -> Result<Fingerprint>;
}
impl FingerprintB for RuntimeResources {
	fn fingerprint_b(&self) -> Result<Fingerprint> {
		read_native_fingerprint()
	}
}

// ---- collective prepare: the second walk runs after the commit point ------------

pub fn collective_prepare(resources: &RuntimeResources, plan: RegionPlan) -> Result<PreparedRegion<'_>> {
	step("prepare", |step| {
		let fingerprint = resources.fingerprint_b()?;
		step.require_equal(&fingerprint.validation_epsilon.to_le_bytes());
		let admission = admit_plan(resources, plan, &fingerprint, resources.available())?;
		step.commit(admission, |admission, _effect| admission.materialize()) // walk #2, past the commit point
	})
}
/// Collective run: the brand closure must sit inside the step's admission closure, or a
/// rank that fails run admission would never enter the step. Three closures deep.
pub fn collective_run<'env>(prepared: &mut PreparedRegion<'env>, register: &mut CollectiveRegister<'env>) -> Result<()> {
	let resources = register.inner.resources();
	let bits = prepared.plan.0.num_bits;
	step("run", |step| {
		let shape = (resources, register.inner.num_qubits(), false);
		let current = resources.fingerprint_b()?;
		let PreparedRegion { stamp, operations, pools, .. } = prepared;
		stamp.run(Some(shape), Some(&current), || Ok(vec![false; bits]), |mut token| {
			step.commit((), |(), _effect| {
				for op in operations.iter() {
					execute(op, &mut register.inner, &mut token.payload, pools)?;
				}
				Ok(())
			})
		})?
	})
}

// ======================================================================
// 2. Environment::prepare → run_with_limits, and 3. sample_zeroed
// ======================================================================

pub struct ProgramWalk(pub Program);
pub struct ProgramOps {
	payloads: BTreeMap<usize, std::result::Result<Id<MatrixVariant>, Id<KrausChannel>>>,
	oracle_ids: BTreeMap<usize, u32>,
	reset: Option<Id<ResetMap>>,
}
impl Walk for ProgramWalk {
	type Ops = ProgramOps;
	fn walk<L: Ledger>(&self, ledger: &mut L) -> Result<ProgramOps> {
		let plan = &self.0;
		ledger.fixed(plan.ir_bytes + plan.source_bytes + plan.num_qubits * 32)?;
		let mut payloads = BTreeMap::new();
		for (&id, payload) in &plan.payloads {
			ledger.fixed(192)?;
			payloads.insert(
				id,
				match payload {
					QuantumPayload::Matrix { matrix, control_states } => Ok(ledger.request::<MatrixVariant>((matrix.clone(), control_states.to_vec()))?),
					QuantumPayload::Channel { kraus } => Err(ledger.request::<KrausChannel>(kraus.clone())?),
				},
			);
		}
		let mut oracle_ids = BTreeMap::new();
		for id in &plan.reachable_captures {
			ledger.fixed(128)?;
			oracle_ids.insert(*id, ledger.oracle(&plan.oracle_captures[id], &[])?);
		}
		for request in plan.static_gates.values() {
			ledger.fixed(128 + 4 * request.targets.len())?;
		}
		let reset = if plan.has_reset { Some(ledger.request::<ResetMap>(())?) } else { None };
		Ok(ProgramOps { payloads, oracle_ids, reset })
	}
}
pub struct PreparedProgram<'env> {
	pools: Pools,
	ops: ProgramOps,
	stamp: Stamp<'env>,
	reservation: Reservation<'env>,
	plan: ProgramWalk,
}
pub fn prepare(environment: &Environment, plan: Program) -> Result<PreparedProgram<'_>> {
	let resources = &environment.resources;
	let fingerprint = resources.fingerprint_b()?;
	let plan = ProgramWalk(plan);
	let estimate = admit(&plan, &fingerprint, resources.available(), resources.gpu)?;
	let reservation = resources.reserve(estimate.total)?;
	let (pools, ops) = materialize(&plan, resources.gpu)?;
	let density = ops.payloads.values().any(std::result::Result::is_err);
	Ok(PreparedProgram {
		pools,
		ops,
		stamp: Stamp::new(resources, plan.0.num_qubits, density, Some(fingerprint)),
		reservation,
		plan,
	})
}
impl<'env> PreparedProgram<'env> {
	pub fn retained_bytes(&self) -> usize {
		self.reservation.bytes()
	}
	pub fn run_with_limits<K: RegisterKind>(&mut self, register: &mut Register<'env, K>) -> Result<usize> {
		let current = register.resources().fingerprint_b()?;
		let shape = (register.resources(), register.num_qubits(), register.is_density());
		let Self { stamp, ops, pools, .. } = self;
		stamp.run(Some(shape), Some(&current), || Ok(()), |_token| run_ops(ops, pools, register))?
	}
	/// The environment-only entry is the same closure with `register: None`. The register is
	/// created inside the closure, so the shot loop lives inside it too.
	pub fn sample_zeroed(&mut self, shots: usize, seeds: &[u32]) -> Result<Vec<usize>> {
		let environment = self.reservation.environment;
		let current = environment.fingerprint_b()?;
		let width = self.plan.0.num_qubits;
		let density = self.stamp.requires_density();
		let Self { stamp, ops, pools, .. } = self;
		stamp.run(None, Some(&current), || Ok(()), |_token| {
			let _storage = environment.reserve(shots * 64)?;
			native(format!("setSeeds({seeds:?})"));
			let mut runs = Vec::new();
			if density {
				let mut register = environment.density_matrix(width)?;
				for _ in 0..shots {
					register.init_zero();
					runs.push(run_ops(ops, pools, &mut register)?);
				}
			} else {
				let mut register = environment.state_vector(width)?;
				for _ in 0..shots {
					register.init_zero();
					runs.push(run_ops(ops, pools, &mut register)?);
				}
			}
			Ok(runs)
		})?
	}
}
fn run_ops<K: RegisterKind>(ops: &ProgramOps, pools: &Pools, register: &mut Register<'_, K>) -> Result<usize> {
	let mut steps = 0;
	for entry in ops.payloads.values() {
		match entry {
			Ok(matrix) => register.apply(&format!("payload matrix ({} B)", pools.get(*matrix)?.layout_bytes)),
			Err(channel) => register.apply(&format!("payload channel ({} B)", pools.get(*channel)?.layout_bytes)),
		}
		steps += 1;
	}
	for body in ops.oracle_ids.values() {
		register.apply(&format!("oracle {body}"));
		steps += 1;
	}
	if let Some(reset) = ops.reset
		&& register.is_density()
	{
		register.apply(&format!("reset ({} B)", pools.get(reset)?.layout_bytes));
	}
	Ok(steps)
}

// ======================================================================
// Measured: today's shape with `resize` renamed. The owner keeps two fields in step.
// ======================================================================

pub struct ReplayGateExecutor<'env> {
	controls: NativeControls,
	reservation: Reservation<'env>,
}
impl<'env> ReplayGateExecutor<'env> {
	pub fn with_resources(resources: &'env RuntimeResources, width: usize) -> Result<Self> {
		let upper = width * (3 * size_of::<i32>() + size_of::<usize>()) + size_of::<i32>();
		let mut reservation = resources.reserve(upper)?;
		let controls = NativeControls::with_capacity(width)?;
		reservation.shrink_to(controls.retained_bytes())?;
		Ok(Self { controls, reservation })
	}
	pub fn retained_bytes(&self) -> usize {
		let _ = &self.controls;
		self.reservation.bytes()
	}
}
