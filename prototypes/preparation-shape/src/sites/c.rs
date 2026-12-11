//! The three real preparations, rewritten against design C (the `Prepared<Ops>` shell).
use crate::a_requests::{ChannelId, MatrixId, PreparationInputs, Requests, ResetId, RunToken, Shaped};
use crate::c_shell::{self, Admission, Prepared};
use crate::domain::*;
use crate::step::step;
use std::collections::BTreeMap;

// ======================================================================
// 1. admit_plan → materialize → admit_run / run_admitted
// ======================================================================

pub enum PreparedOp {
	Numerical { cache: MatrixId },
	Channel { cache: ChannelId },
	Reset { cache: ResetId },
	Measure { bit: usize },
	Other,
	Conditional { bit: usize, expected: bool, operation: Box<PreparedOp> },
}
pub struct RegionOps {
	operations: Vec<PreparedOp>,
	bits: Vec<bool>,
}
fn walk(op: &Operation, r: &mut Requests) -> Result<PreparedOp> {
	r.fixed(64)?;
	Ok(match op {
		Operation::Numerical { matrix, controls, .. } => PreparedOp::Numerical { cache: r.matrix(matrix, &profile(controls))? },
		Operation::Channel { kraus, .. } => PreparedOp::Channel { cache: r.channel(kraus)? },
		Operation::Reset { .. } => PreparedOp::Reset { cache: r.reset()? },
		Operation::Measure { bit, .. } => PreparedOp::Measure { bit: *bit },
		Operation::Oracle { fragment, controls, .. } => {
			r.oracle(fragment, &profile(controls))?;
			PreparedOp::Other
		}
		Operation::Gate { .. } => PreparedOp::Other,
		Operation::Conditional { bit, expected, operation } => PreparedOp::Conditional {
			bit: *bit,
			expected: *expected,
			operation: Box::new(walk(operation, r)?),
		},
	})
}
pub struct AdmittedPlan<'env> {
	inner: Admission<'env, RegionOps>,
	plan: RegionPlan,
}
pub fn admit_plan<'env>(resources: &'env RuntimeResources, plan: RegionPlan, inputs: &PreparationInputs) -> Result<AdmittedPlan<'env>> {
	let inner = c_shell::admit(resources, inputs, plan.num_qubits, |r| {
		r.fixed(plan.num_bits + plan.provenance_bytes)?;
		r.scratch(plan.num_bits)?;
		Ok(RegionOps {
			operations: plan.instructions.iter().map(|op| walk(op, r)).collect::<Result<_>>()?,
			bits: vec![false; plan.num_bits],
		})
	})?;
	Ok(AdmittedPlan { inner, plan })
}
impl<'env> AdmittedPlan<'env> {
	pub fn materialize(self) -> Result<PreparedRegion<'env>> {
		Ok(PreparedRegion {
			inner: self.inner.materialize()?,
			_plan: self.plan,
		})
	}
}
pub struct PreparedRegion<'env> {
	inner: Prepared<'env, RegionOps>,
	_plan: RegionPlan,
}
impl<'env> PreparedRegion<'env> {
	pub fn retained_bytes(&self) -> usize {
		self.inner.retained_bytes()
	}
	pub fn run_admitted<K: RegisterKind>(&mut self, register: &mut Register<'env, K>, token: &RunToken<'env>) -> Result<()> {
		let (ops, pools) = self.inner.parts(token);
		ops.bits.fill(false);
		for op in &ops.operations {
			execute(op, register, &mut ops.bits, pools);
		}
		Ok(())
	}
	pub fn run<K: RegisterKind>(&mut self, register: &mut Register<'env, K>) -> Result<()> {
		let token = self.inner.admit_run(register.shape(), &self.inner.environment().fingerprint()?)?;
		self.run_admitted(register, &token)
	}
}
fn execute<K: RegisterKind>(op: &PreparedOp, register: &mut Register<'_, K>, bits: &mut [bool], pools: &crate::a_requests::Pools) {
	match op {
		PreparedOp::Numerical { cache } => register.apply(&format!("applyCompMatr({} B)", pools.matrix(*cache).layout_bytes)),
		PreparedOp::Channel { cache } => register.apply(&format!("mixKrausMap({} B)", pools.channel(*cache).layout_bytes)),
		PreparedOp::Reset { cache } => register.apply(&format!("reset({} B)", pools.reset(*cache).layout_bytes)),
		PreparedOp::Measure { bit } => {
			bits[*bit] = true;
			register.apply("measure");
		}
		PreparedOp::Other => register.apply("gate/oracle"),
		PreparedOp::Conditional { bit, expected, operation } => {
			if bits[*bit] == *expected {
				execute(operation, register, bits, pools);
			}
		}
	}
}
pub fn collective_prepare(resources: &RuntimeResources, plan: RegionPlan) -> Result<PreparedRegion<'_>> {
	step("prepare", |step| {
		let inputs = resources.preparation_inputs()?;
		step.require_equal(&inputs.fingerprint.validation_epsilon.to_le_bytes());
		let admission = admit_plan(resources, plan, &inputs)?;
		step.commit(admission, |admission, _effect| admission.materialize())
	})
}

// ======================================================================
// 2. Environment::prepare → run_with_limits, 3. sample_zeroed
// ======================================================================

pub struct ProgramOps {
	payloads: BTreeMap<usize, std::result::Result<MatrixId, ChannelId>>,
	reset: Option<ResetId>,
	controls: NativeControls,
}
pub struct PreparedProgram<'env> {
	inner: Prepared<'env, ProgramOps>,
	plan: Program,
}
pub fn prepare(environment: &Environment, plan: Program) -> Result<PreparedProgram<'_>> {
	let resources = &environment.resources;
	let inputs = resources.preparation_inputs()?;
	let width = plan.num_qubits;
	let inner = c_shell::admit(resources, &inputs, width, |r| {
		r.fixed(plan.ir_bytes + plan.source_bytes)?;
		let mut payloads = BTreeMap::new();
		for (&id, payload) in &plan.payloads {
			r.fixed(192)?;
			payloads.insert(
				id,
				match payload {
					QuantumPayload::Matrix { matrix, control_states } => Ok(r.matrix(matrix, control_states)?),
					QuantumPayload::Channel { kraus } => Err(r.channel(kraus)?),
				},
			);
		}
		for id in &plan.reachable_captures {
			r.fixed(128)?;
			r.oracle(&plan.oracle_captures[id], &[])?;
		}
		let reset = plan.has_reset.then(|| r.reset()).transpose()?;
		r.scratch(width * 32)?;
		Ok(ProgramOps {
			payloads,
			reset,
			controls: NativeControls::with_capacity(width)?,
		})
	})?
	.materialize()?;
	Ok(PreparedProgram { inner, plan })
}
impl<'env> PreparedProgram<'env> {
	pub fn retained_bytes(&self) -> usize {
		self.inner.retained_bytes()
	}
	pub fn run_with_limits<K: RegisterKind>(&mut self, register: &mut Register<'env, K>) -> Result<usize> {
		let token = self.inner.admit_run(register.shape(), &self.inner.environment().fingerprint()?)?;
		self.run_admitted(register, &token)
	}
	fn run_admitted<K: RegisterKind>(&mut self, register: &mut Register<'env, K>, token: &RunToken<'env>) -> Result<usize> {
		let (ops, pools) = self.inner.parts(token);
		let mut steps = 0;
		for entry in ops.payloads.values() {
			match entry {
				Ok(m) => register.apply(&format!("payload matrix ({} B)", pools.matrix(*m).layout_bytes)),
				Err(c) => register.apply(&format!("payload channel ({} B)", pools.channel(*c).layout_bytes)),
			}
			steps += 1;
		}
		if let Some(reset) = ops.reset
			&& register.is_density()
		{
			register.apply(&format!("reset ({} B)", pools.reset(reset).layout_bytes));
		}
		let _ = &ops.controls;
		Ok(steps)
	}
	pub fn sample_zeroed(&mut self, shots: usize, seeds: &[u32]) -> Result<Vec<usize>> {
		let environment = self.inner.environment();
		let token = self.inner.admit_environment(&environment.fingerprint()?)?;
		let _storage = environment.reserve(shots * 64)?;
		native(format!("setSeeds({seeds:?})"));
		let width = self.plan.num_qubits;
		let mut runs = Vec::new();
		if self.inner.requires_density() {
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
