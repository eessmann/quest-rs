//! The three real preparations, rewritten against design A (requests value).
use crate::a_requests::*;
use crate::domain::*;
use crate::step::step;
use std::collections::BTreeMap;

// ======================================================================
// 1. `RuntimeResources::admit_plan` → `AdmittedPlan::materialize` →
//    `PreparedRegion::admit_run` / `run_admitted`
// ======================================================================

/// Each op stores the ids its requests returned. Built once, in the walk.
pub enum PreparedOp {
	Gate { targets: Vec<i32>, controls: NativeControls },
	Numerical { cache: MatrixId, targets: Vec<i32> },
	Channel { cache: ChannelId, targets: Vec<i32> },
	Reset { target: usize, cache: ResetId },
	Measure { qubit: usize, bit: usize },
	Oracle { body: OracleId, targets: Vec<usize>, adjoint: bool },
	Conditional { bit: usize, expected: bool, operation: Box<PreparedOp> },
}
const SLOT: usize = 64;

/// The single walk: charge, request, build. Replaces `estimate`/`estimate_native`,
/// `include_operation`, `admit_operation_unitaries` and `prepare_operation`.
fn walk(operation: &Operation, requests: &mut Requests) -> Result<PreparedOp> {
	let wires = |qubits: &[usize]| qubits.iter().map(|&q| i32::try_from(q).map_err(|_| Error::Overflow)).collect::<Result<Vec<_>>>();
	requests.fixed(SLOT)?;
	Ok(match operation {
		Operation::Gate { targets, controls } => {
			requests.fixed(4 * targets.len())?;
			requests.scratch(8 * controls.len())?;
			PreparedOp::Gate {
				targets: wires(targets)?,
				controls: NativeControls::with_capacity(controls.len())?,
			}
		}
		Operation::Numerical { matrix, targets, controls } => {
			requests.fixed(4 * (targets.len() + controls.len()))?;
			PreparedOp::Numerical {
				cache: requests.matrix(matrix, &profile(controls))?,
				targets: wires(targets)?,
			}
		}
		Operation::Channel { kraus, targets } => {
			requests.fixed(4 * targets.len())?;
			PreparedOp::Channel {
				cache: requests.channel(kraus)?,
				targets: wires(targets)?,
			}
		}
		Operation::Reset { qubit } => PreparedOp::Reset {
			target: *qubit,
			cache: requests.reset()?,
		},
		Operation::Measure { qubit, bit } => PreparedOp::Measure { qubit: *qubit, bit: *bit },
		Operation::Oracle { fragment, targets, controls } => {
			requests.fixed(8 * targets.len())?;
			PreparedOp::Oracle {
				body: requests.oracle(fragment, &profile(controls))?,
				targets: targets.clone(),
				adjoint: fragment.adjoint,
			}
		}
		Operation::Conditional { bit, expected, operation } => PreparedOp::Conditional {
			bit: *bit,
			expected: *expected,
			operation: Box::new(walk(operation, requests)?),
		},
	})
}

/// Admitted phase: requests, estimate, reservation and stamp. No native handles.
pub struct AdmittedPlan<'env> {
	plan: RegionPlan,
	operations: Vec<PreparedOp>,
	admitted: Admitted,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
}
pub trait AdmitPlan {
	fn admit_plan(&self, plan: RegionPlan, inputs: &PreparationInputs) -> Result<AdmittedPlan<'_>>;
}
impl AdmitPlan for RuntimeResources {
	/// `inputs` is the caller's one native read. Everything here is pure except `reserve`.
	fn admit_plan(&self, plan: RegionPlan, inputs: &PreparationInputs) -> Result<AdmittedPlan<'_>> {
		let mut requests = Requests::new(inputs, plan.num_qubits)?;
		requests.fixed(plan.num_bits + plan.provenance_bytes)?;
		requests.scratch(plan.num_bits)?; // the retained zeroed bits
		let operations = plan.instructions.iter().map(|op| walk(op, &mut requests)).collect::<Result<Vec<_>>>()?;
		let admitted = requests.admit()?;
		let reservation = self.reserve(admitted.bytes())?;
		let stamp = NumericalStamp::new(self, plan.num_qubits, &admitted, inputs);
		Ok(AdmittedPlan {
			plan,
			operations,
			admitted,
			stamp,
			reservation,
		})
	}
}
impl<'env> AdmittedPlan<'env> {
	pub fn estimate(&self) -> &Estimate {
		self.admitted.estimate()
	}
	/// Only native allocation can fail here. A collective caller runs it after the commit point.
	pub fn materialize(self) -> Result<PreparedRegion<'env>> {
		let pools = self.admitted.materialize()?;
		Ok(PreparedRegion {
			bits: vec![false; self.plan.num_bits],
			pools,
			operations: self.operations,
			stamp: self.stamp,
			reservation: self.reservation,
			plan: self.plan,
		})
	}
}

pub struct PreparedRegion<'env> {
	pools: Pools,
	operations: Vec<PreparedOp>,
	bits: Vec<bool>,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
	plan: RegionPlan,
}
impl<'env> PreparedRegion<'env> {
	pub fn pools(&self) -> &Pools {
		&self.pools
	}
	pub fn retained_bytes(&self) -> usize {
		self.reservation.bytes()
	}
	pub fn num_qubits(&self) -> usize {
		self.plan.num_qubits
	}
	/// Pure: returns the token; the bits are retained scratch now.
	pub fn admit_run(&self, register: RegisterShape<'_>, current: &Fingerprint) -> Result<RunToken<'env>> {
		self.stamp.admit_run(register, current)
	}
	pub fn accepts(&self, token: &RunToken<'_>) -> bool {
		self.stamp.accepts(token)
	}
	pub fn covers(&self, part: &PreparedRegion<'_>) -> Result<()> {
		self.stamp.covers(&part.stamp)
	}
	pub fn run_admitted<K: RegisterKind>(&mut self, register: &mut Register<'env, K>, token: &RunToken<'env>) -> Result<()> {
		debug_assert!(token.is_for(register.shape()) && self.stamp.accepts(token));
		self.bits.fill(false);
		for operation in &self.operations {
			execute(operation, register, &mut self.bits, &self.pools)?;
		}
		Ok(())
	}
	/// Today's one-call `run`.
	pub fn run<K: RegisterKind>(&mut self, register: &mut Register<'env, K>) -> Result<()> {
		let token = self.admit_run(register.shape(), &register.resources().fingerprint()?)?;
		self.run_admitted(register, &token)
	}
}
fn execute<K: RegisterKind>(op: &PreparedOp, register: &mut Register<'_, K>, bits: &mut [bool], pools: &Pools) -> Result<()> {
	match op {
		PreparedOp::Gate { .. } => register.apply("gate"),
		PreparedOp::Numerical { cache, .. } => register.apply(&format!("applyCompMatr({} B)", pools.matrix(*cache).layout_bytes)),
		PreparedOp::Channel { cache, .. } => register.apply(&format!("mixKrausMap({} B)", pools.channel(*cache).layout_bytes)),
		PreparedOp::Reset { cache, .. } => {
			if register.is_density() {
				register.apply(&format!("mixKrausMap(reset, {} B)", pools.reset(*cache).layout_bytes));
			} else {
				register.apply("measure+X");
			}
		}
		PreparedOp::Measure { bit, .. } => {
			bits[*bit] = true;
			register.apply("measure");
		}
		PreparedOp::Oracle { body, .. } => register.apply(&format!("oracle body {body:?}")),
		PreparedOp::Conditional { bit, expected, operation } => {
			if bits[*bit] == *expected {
				execute(operation, register, bits, pools)?;
			}
		}
	}
	Ok(())
}

// ---- the QSVT composite: one run admission per owner tree --------------------

/// `qsvt::PreparedTransform`, cut to its two regions.
pub struct PreparedTransform<'env> {
	main: PreparedRegion<'env>,
	continuation: Option<PreparedRegion<'env>>,
}
impl<'env> PreparedTransform<'env> {
	/// One `PreparationInputs` for every part, so their fingerprints agree by construction.
	pub fn prepare(resources: &'env RuntimeResources, main: RegionPlan, continuation: Option<RegionPlan>) -> Result<Self> {
		let inputs = resources.preparation_inputs()?;
		let main = resources.admit_plan(main, &inputs)?;
		let continuation = continuation.map(|plan| resources.admit_plan(plan, &inputs)).transpose()?;
		if let Some(part) = &continuation {
			main.stamp.covers(&part.stamp)?; // coverage is preparation admission, before materialize
		}
		Ok(Self {
			main: main.materialize()?,
			continuation: continuation.map(AdmittedPlan::materialize).transpose()?,
		})
	}
	/// Was `(Vec<bool>, Option<Vec<bool>>)`. Now one token from the root, passed down.
	pub fn run(&mut self, register: &mut Register<'env, StateVector>) -> Result<()> {
		let token = self.main.admit_run(register.shape(), &register.resources().fingerprint()?)?;
		debug_assert!(self.continuation.as_ref().is_none_or(|c| c.accepts(&token)));
		self.main.run_admitted(register, &token)?;
		if let Some(continuation) = &mut self.continuation {
			continuation.run_admitted(register, &token)?;
		}
		Ok(())
	}
}

// ---- the collective caller (collective.rs:369-370, :631-637) ------------------

pub struct CollectivePreparedProgram<'env> {
	inner: PreparedRegion<'env>,
	output_bytes: usize,
}
impl<'env> CollectivePreparedProgram<'env> {
	pub fn prepare(resources: &'env RuntimeResources, plan: RegionPlan) -> Result<Self> {
		step("prepare", |step| {
			let inputs = resources.preparation_inputs()?;
			step.require_equal(&fingerprint_bytes(&inputs.fingerprint)); // ranks agree on one fingerprint
			let admission = resources.admit_plan(plan, &inputs)?; // local admission: pure walk + reserve
			step.commit(admission, |admission, _effect| {
				Ok(Self {
					inner: admission.materialize()?, // native allocation after the commit point
					output_bytes: 128,
				})
			})
		})
	}
	/// The token borrows neither `self.inner` nor `register`, so the effect takes `&mut` on both.
	pub fn run(&mut self, register: &mut CollectiveRegister<'env>) -> Result<()> {
		let resources = register.inner.resources();
		step("run", |step| {
			let token = self.inner.admit_run(register.shape(), &resources.fingerprint()?)?;
			let storage = resources.reserve(self.output_bytes)?;
			step.commit((token, storage), |(token, _storage), _effect| self.inner.run_admitted(&mut register.inner, &token))
		})
	}
}
fn fingerprint_bytes(fingerprint: &Fingerprint) -> [u8; 8] {
	fingerprint.validation_epsilon.to_le_bytes()
}

// ======================================================================
// 2. `Environment::prepare` → `PreparedProgram::run_with_limits`
// ======================================================================

enum PayloadEntry {
	Matrix { cache: MatrixId, width: usize },
	Channel { cache: ChannelId, width: usize },
}
pub struct StaticGate {
	targets: Vec<i32>,
}
pub struct PreparedProgram<'env> {
	pools: Pools,
	payloads: BTreeMap<usize, PayloadEntry>,
	static_gates: BTreeMap<usize, StaticGate>,
	oracle_ids: BTreeMap<usize, (OracleId, bool)>,
	reset: Option<ResetId>,
	controls: NativeControls,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
	plan: Program,
}
pub trait Prepare {
	fn prepare(&self, plan: Program) -> Result<PreparedProgram<'_>>;
}
impl Prepare for Environment {
	/// Both phases in one call. One walk over payloads, captures, static gates and reset.
	fn prepare(&self, plan: Program) -> Result<PreparedProgram<'_>> {
		let inputs = self.resources.preparation_inputs()?;
		let width = plan.num_qubits;
		let mut requests = Requests::new(&inputs, width)?;
		requests.fixed(plan.ir_bytes + plan.source_bytes)?;
		let payloads = plan
			.payloads
			.iter()
			.map(|(&id, payload)| {
				requests.fixed(192)?;
				Ok((
					id,
					match payload {
						QuantumPayload::Matrix { matrix, control_states } => PayloadEntry::Matrix {
							cache: requests.matrix(matrix, control_states)?,
							width: matrix.dimension().ilog2() as usize + control_states.len(),
						},
						QuantumPayload::Channel { kraus } => PayloadEntry::Channel {
							cache: requests.channel(kraus)?,
							width: kraus[0].dimension().ilog2() as usize,
						},
					},
				))
			})
			.collect::<Result<BTreeMap<_, _>>>()?;
		let oracle_ids = plan
			.reachable_captures
			.iter()
			.map(|id| {
				let fragment = &plan.oracle_captures[id];
				requests.fixed(128)?;
				Ok((*id, (requests.oracle(fragment, &[])?, fragment.adjoint)))
			})
			.collect::<Result<BTreeMap<_, _>>>()?;
		let static_gates = plan
			.static_gates
			.iter()
			.map(|(&id, request)| {
				requests.fixed(128 + 4 * request.targets.len() + 32 * request.controls.len())?;
				Ok((id, StaticGate { targets: request.targets.iter().map(|&t| t as i32).collect() }))
			})
			.collect::<Result<BTreeMap<_, _>>>()?;
		let reset = plan.has_reset.then(|| requests.reset()).transpose()?;
		requests.scratch(width * 32)?;
		let controls = NativeControls::with_capacity(width)?;
		let admitted = requests.admit()?;
		let reservation = self.resources.reserve(admitted.bytes())?;
		let stamp = NumericalStamp::new(&self.resources, width, &admitted, &inputs);
		Ok(PreparedProgram {
			pools: admitted.materialize()?,
			payloads,
			static_gates,
			oracle_ids,
			reset,
			controls,
			stamp,
			reservation,
			plan,
		})
	}
}
#[derive(Debug)]
pub struct RunOutput {
	pub steps: usize,
}
pub struct InterpreterLimits {
	pub storage_bytes: usize,
}
impl<'env> PreparedProgram<'env> {
	pub fn pools(&self) -> &Pools {
		&self.pools
	}
	pub fn retained_bytes(&self) -> usize {
		self.reservation.bytes()
	}
	pub fn run_with_limits<K: RegisterKind>(&mut self, register: &mut Register<'env, K>, mut limits: InterpreterLimits) -> Result<RunOutput> {
		let environment = self.stamp.shape().environment();
		let token = self.stamp.admit_run(register.shape(), &environment.fingerprint()?)?;
		limits.storage_bytes = limits.storage_bytes.min(environment.available());
		let _run_storage = environment.reserve(limits.storage_bytes)?;
		self.run_admitted(register, &token)
	}
	fn run_admitted<K: RegisterKind>(&mut self, register: &mut Register<'env, K>, token: &RunToken<'env>) -> Result<RunOutput> {
		debug_assert!(token.is_for(register.shape()));
		let mut steps = 0;
		for gate in self.static_gates.values() {
			register.apply(&format!("static gate {:?}", gate.targets));
			steps += 1;
		}
		for entry in self.payloads.values() {
			match entry {
				PayloadEntry::Matrix { cache, width } => register.apply(&format!("payload matrix w={width} ({} B)", self.pools.matrix(*cache).layout_bytes)),
				PayloadEntry::Channel { cache, width } => register.apply(&format!("payload channel w={width} ({} B)", self.pools.channel(*cache).layout_bytes)),
			}
			steps += 1;
		}
		for (body, adjoint) in self.oracle_ids.values() {
			register.apply(&format!("oracle {body:?} adjoint={adjoint}"));
			steps += 1;
		}
		if let Some(reset) = self.reset
			&& register.is_density()
		{
			register.apply(&format!("reset ({} B)", self.pools.reset(reset).layout_bytes));
		}
		let _ = &self.controls;
		Ok(RunOutput { steps })
	}

	// ==================================================================
	// 3. `PreparedProgram::sample_zeroed`: environment-only run admission
	// ==================================================================

	/// One fingerprint read per batch (today: one per batch plus one per shot).
	pub fn sample_zeroed(&mut self, shots: usize, seeds: &[u32]) -> Result<Vec<RunOutput>> {
		if seeds.is_empty() || seeds.len() > 16 {
			return Err(Error::Value("sampling requires between 1 and 16 explicit RNG seeds"));
		}
		let environment = self.stamp.shape().environment();
		let token = self.stamp.admit_environment(&environment.fingerprint()?)?; // before storage, seeding, registers
		let _storage = environment.reserve(shots * 64)?;
		native(format!("setSeeds({seeds:?})"));
		let width = self.plan.num_qubits;
		let mut runs = Vec::with_capacity(shots);
		if self.stamp.shape().requires_density() {
			let mut register = environment.density_matrix(width)?;
			for _ in 0..shots {
				register.init_zero();
				runs.push(self.run_admitted(&mut register, &token)?);
			}
		} else {
			let mut register = environment.state_vector(width)?;
			for _ in 0..shots {
				register.init_zero();
				runs.push(self.run_admitted(&mut register, &token)?);
			}
		}
		Ok(runs)
	}
}

// ======================================================================
// Measured entries: `ReplayGateExecutor::with_resources` (replay_native.rs:26-56)
// ======================================================================

pub struct ReplayGateExecutor<'env> {
	controls: Measured<'env, NativeControls>,
	stamp: Stamp<'env>,
}
impl<'env> ReplayGateExecutor<'env> {
	pub fn with_resources(resources: &'env RuntimeResources, width: usize) -> Result<Self> {
		let upper = width * (3 * size_of::<i32>() + size_of::<usize>()) + size_of::<i32>();
		Ok(Self {
			controls: Measured::new(resources, upper, || NativeControls::with_capacity(width))?,
			stamp: Stamp::new(resources, width, false),
		})
	}
	pub fn retained_bytes(&self) -> usize {
		self.controls.bytes()
	}
	pub fn stamp(&self) -> &Stamp<'env> {
		&self.stamp
	}
}
/// `prepare_matching_lcu`'s growth site (matching_lcu.rs:267-271): the targets vector is
/// allocated, then the metadata charge grows. Under shrink-only it becomes its own entry,
/// charged before the allocation.
pub fn weighted_targets<'env>(resources: &'env RuntimeResources, child: &[usize], selectors: &[usize]) -> Result<Measured<'env, Vec<usize>>> {
	Measured::new(resources, (child.len() + selectors.len()) * size_of::<usize>(), || {
		let mut out = Vec::with_capacity(child.len() + selectors.len());
		out.extend_from_slice(child);
		out.extend_from_slice(selectors);
		Ok(out)
	})
}
