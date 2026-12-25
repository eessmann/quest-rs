//! PROTOTYPE, throwaway. Runs both forms of a program and compares them.
use super::super::{ClassicalValue, GateRequest, InterpreterLimits, QuantumBackend, RunInputs, RuntimeCause, RuntimeError, RuntimeValue, zero_runtime_value};
use super::facts::Facts;
use super::ir::{LOp, LProgram, LTy};
use super::promote::{Options, Report, promote_with};
use super::schedule::{self, Rng};
use super::{run, verify};
use crate::classical::{ScalarType, ScalarValue};
use crate::matrix::MatrixPolicy;
use crate::quantum::GateAction;
use crate::semantic::CompileLimits;
use crate::ssa::{Interface, QuantumFlow, QuantumFlowLimits, Type, VerifiedProgram};
use num_complex::Complex64;
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Debug, thiserror::Error)]
#[error("simulator: {0}")]
pub struct SimError(String);

pub struct Sim {
	pub state: Vec<Complex64>,
	rng: Rng,
	pub events: Vec<(char, usize, bool)>,
	pub gates: usize,
}
impl Sim {
	pub fn new(qubits: usize, seed: u64) -> Self {
		let mut state = vec![Complex64::new(0.0, 0.0); 1 << qubits];
		state[0] = Complex64::new(1.0, 0.0);
		Self { state, rng: Rng(seed), events: vec![], gates: 0 }
	}
	fn sample(&mut self, qubit: usize) -> bool {
		let bit = 1usize << qubit;
		let one: f64 =
			self.state.iter().enumerate().filter(|(n, _)| n & bit != 0).map(|(_, a)| a.norm_sqr()).sum();
		let outcome = self.rng.unit() < one;
		let scale = 1.0 / if outcome { one } else { 1.0 - one }.sqrt();
		for (n, a) in self.state.iter_mut().enumerate() {
			*a = if (n & bit != 0) == outcome { *a * scale } else { Complex64::new(0.0, 0.0) };
		}
		outcome
	}
}
impl QuantumBackend for Sim {
	type Error = SimError;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> Result<(), SimError> {
		self.gates += 1;
		let on = |n: usize| request.controls.iter().all(|c| (n >> c.qubit & 1 == 1) == c.positive);
		match request.action().map_err(|e| SimError(e.to_string()))? {
			GateAction::GlobalPhase(angle) => {
				for (n, a) in self.state.iter_mut().enumerate() {
					if on(n) {
						*a *= Complex64::from_polar(1.0, angle);
					}
				}
			}
			GateAction::Gate(gate) => {
				let m = gate.matrix(MatrixPolicy::default()).map_err(|e| SimError(e.to_string()))?;
				let m = m.view();
				let t = request.targets;
				let mask = t.iter().fold(0, |m, q| m | 1usize << q);
				let old = self.state.clone();
				for n in (0..old.len()).filter(|n| n & mask == 0 && on(*n)) {
					let at = |local: usize| t.iter().enumerate().fold(n, |v, (k, q)| v | (local >> k & 1) << q);
					for r in 0..1 << t.len() {
						self.state[at(r)] = (0..1 << t.len()).map(|c| m[(r, c)] * old[at(c)]).sum();
					}
				}
			}
		}
		Ok(())
	}
	fn measure(&mut self, qubit: usize) -> Result<bool, SimError> {
		let outcome = self.sample(qubit);
		self.events.push(('m', qubit, outcome));
		Ok(outcome)
	}
	fn reset(&mut self, qubit: usize) -> Result<(), SimError> {
		let outcome = self.sample(qubit);
		self.events.push(('r', qubit, outcome));
		if outcome {
			for n in 0..self.state.len() {
				if n >> qubit & 1 == 0 {
					self.state.swap(n, n | 1 << qubit);
				}
			}
		}
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> Result<(), SimError> {
		Ok(())
	}
}

/// What a caller may rely on: results if it worked, or cause, place and samples if not.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
	Done { outputs: BTreeMap<String, ClassicalValue>, events: Vec<(char, usize, bool)> },
	Failed { cause: String, span: Option<crate::SourceSpan>, events: Vec<(char, usize, bool)> },
	Limit,
}
fn outcome(result: Result<BTreeMap<String, ClassicalValue>, RuntimeError<SimError>>, sim: &Sim) -> Outcome {
	let events = sim.events.clone();
	match result {
		Ok(outputs) => Outcome::Done { outputs, events },
		Err(e) if matches!(e.cause, RuntimeCause::StepLimit | RuntimeCause::StorageLimit | RuntimeCause::FrameLimit) => Outcome::Limit,
		Err(e) => Outcome::Failed { cause: e.cause.to_string(), span: e.span.map(|s| *s), events },
	}
}

fn random_inputs(program: &VerifiedProgram, rng: &mut Rng, trial: usize) -> RunInputs {
	fn scalar(ty: ScalarType, rng: &mut Rng, trial: usize) -> ScalarValue {
		let small = if trial == 0 { rng.below(2) as i128 } else { rng.below(6) as i128 - i128::from(trial > 3) };
		match ty {
			ScalarType::Bool => ScalarValue::boolean(rng.below(2) == 1),
			ScalarType::Int(w) => ScalarValue::signed(w, small).or_else(|_| ScalarValue::signed(w, 0)).unwrap(),
			ScalarType::Uint(w) => ScalarValue::unsigned(w, small.unsigned_abs() as u64).or_else(|_| ScalarValue::unsigned(w, 0)).unwrap(),
			ScalarType::Float(w) => ScalarValue::floating(w, rng.unit() * 3.0).unwrap(),
			ScalarType::Angle(w) => ScalarValue::angle_bits(w, rng.next() >> 40).or_else(|_| ScalarValue::angle_bits(w, 1)).unwrap(),
			ScalarType::Bit(w) => ScalarValue::bitstring(&(0..w.value()).map(|_| if rng.below(2) == 1 { '1' } else { '0' }).collect::<String>()).unwrap(),
		}
	}
	fn fill(value: &mut ClassicalValue, rng: &mut Rng, trial: usize) {
		match value {
			ClassicalValue::Scalar(s) => *s = scalar(s.ty(), rng, trial),
			ClassicalValue::Array(items) => items.iter_mut().for_each(|v| fill(v, rng, trial)),
		}
	}
	let mut inputs = RunInputs::default();
	for slot in program.slots().iter().filter(|s| s.interface == Interface::Input) {
		let value = match &slot.ty {
			Type::Scalar(ty) => ClassicalValue::Scalar(scalar(*ty, rng, trial)),
			ty => {
				let Ok::<_, RuntimeCause<SimError>>(RuntimeValue::Classical(mut v)) = zero_runtime_value(ty) else { continue };
				fill(&mut v, rng, trial);
				v
			}
		};
		inputs.insert(slot.name.clone(), value).unwrap();
	}
	inputs
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
	pub qubits: usize,
	pub blocks: usize,
	pub instructions: usize,
	pub report: Report,
	pub linear_instructions: usize,
	pub moves: usize,
	pub linear_arguments: usize,
	pub order_arguments: usize,
	pub pass_through: usize,
	pub edges: usize,
	pub depth_register: usize,
	pub depth_flow: usize,
	pub depth_linear: usize,
	pub ns_verify_today: u128,
	pub ns_flow_today: u128,
	pub ns_facts: u128,
	pub ns_promote: u128,
	pub ns_verify_linear: u128,
	pub ns_verify_order: u128,
	pub runs: usize,
	pub failed_runs: usize,
	pub shuffles: usize,
	pub limited: usize,
	pub samples: usize,
	pub worst_amplitude: f64,
	/// Orders that ignore the order token, and how many of those changed the outcome.
	pub unordered: usize,
	pub unordered_changed: usize,
}

fn best<T>(times: usize, mut f: impl FnMut() -> T) -> (u128, T) {
	let mut least = u128::MAX;
	let mut last = None;
	for _ in 0..times {
		let start = Instant::now();
		let value = f();
		least = least.min(start.elapsed().as_nanos());
		last = Some(value);
	}
	(least, last.unwrap())
}

pub fn measure(program: &VerifiedProgram, options: Options, repeats: usize) -> Result<(Stats, LProgram), String> {
	let raw = program.clone().into_unverified();
	let (ns_verify_today, _) = best(repeats, || raw.clone().verify(CompileLimits::default()).unwrap());
	let (ns_clone, _) = best(repeats, || raw.clone());
	let (ns_flow_today, flow) = best(repeats, || QuantumFlow::analyze(program, QuantumFlowLimits::default()));
	let (ns_facts, facts) = best(repeats, || Facts::new(&raw));
	let (ns_promote, promoted) = best(repeats, || promote_with(&facts, options));
	let (linear, report) = promoted?;
	let (ns_verify_linear, checked) = best(repeats, || verify::verify(&linear, None));
	checked?;
	let (with_order, checked) = best(repeats, || verify::verify(&linear, Some(&facts)));
	checked?;
	let mut s = Stats {
		qubits: raw.slots.iter().filter(|s| !s.reference).filter_map(|s| match s.ty { Type::Qubit(n) => Some(n), _ => None }).sum(),
		report,
		ns_verify_today: ns_verify_today.saturating_sub(ns_clone),
		ns_flow_today, ns_facts, ns_promote, ns_verify_linear,
		ns_verify_order: with_order.saturating_sub(ns_verify_linear),
		..Stats::default()
	};
	for block in linear.blocks.iter().flatten() {
		let source = &raw.blocks[block.id.index()];
		s.blocks += 1;
		s.instructions += source.instructions.len();
		s.linear_instructions += block.instructions.len();
		s.moves += block.instructions.iter().filter(|i| matches!(i.op, LOp::TakeStatic { .. } | LOp::PutStatic { .. } | LOp::Take { .. } | LOp::Put { .. })).count();
		s.linear_arguments += block.linear.iter().filter(|a| a.ty != LTy::Order).count();
		s.order_arguments += block.linear.iter().filter(|a| a.ty == LTy::Order).count();
		s.edges += block.term.edges().len();
		let used = block.instructions.iter().flat_map(|i| i.uses()).collect::<std::collections::BTreeSet<_>>();
		s.pass_through += block.linear.iter().filter(|a| a.ty != LTy::Order && !used.contains(&a.value)).count();
		s.depth_register += schedule::depth_by_register(source);
		if let Ok(flow) = &flow {
			s.depth_flow += schedule::depth_by_flow(program, flow, source);
		}
		s.depth_linear += schedule::depth(block);
	}
	Ok((s, linear))
}

/// Run today's form, the linear form, and random orders the linear form allows.
pub fn compare(program: &VerifiedProgram, linear: &LProgram, s: &mut Stats, trials: usize, shuffles: usize) -> Result<(), String> {
	let limits = InterpreterLimits { steps: 60_000, call_frames: 16, storage_bytes: 1 << 28 };
	let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ s.instructions as u64);
	let has_inputs = program.slots().iter().any(|x| x.interface == Interface::Input);
	for trial in 0..if has_inputs { trials } else { trials.div_ceil(2) } {
		let inputs = random_inputs(program, &mut rng, trial);
		let seed = rng.next() | 1;
		let mut old = Sim::new(s.qubits, seed);
		let expected = super::super::Interpreter::new(limits).run(program, &mut old, &inputs, &[]);
		let expected = outcome(expected.map(|o| o.outputs), &old);
		if expected == Outcome::Limit {
			s.limited += 1;
			continue;
		}
		s.runs += 1;
		s.samples += old.events.len();
		let done = matches!(expected, Outcome::Done { .. });
		s.failed_runs += usize::from(!done);
		let mut check = |form: &LProgram, what: &str, s: &mut Stats| -> Result<bool, String> {
			let mut new = Sim::new(s.qubits, seed);
			let got = outcome(run::run(program, form, &mut new, &inputs, InterpreterLimits { steps: 600_000, ..limits }), &new);
			let error = old.state.iter().zip(&new.state).map(|(a, b)| (a - b).norm()).fold(0.0, f64::max);
			if what == "unordered" {
				return Ok(got == expected && (!done || error < 1e-9));
			}
			if got != expected {
				return Err(format!("{what}: expected {expected:?}\n got {got:?}"));
			}
			if done {
				s.worst_amplitude = s.worst_amplitude.max(error);
				if error > 1e-9 {
					return Err(format!("{what}: amplitudes differ by {error}"));
				}
			}
			Ok(true)
		};
		check(linear, "linear", s)?;
		for _ in 0..shuffles {
			let form = schedule::shuffle(linear, &mut rng, true);
			verify::verify(&form, None).map_err(|e| format!("shuffled form rejected: {e}"))?;
			check(&form, "shuffled", s)?;
			s.shuffles += 1;
			let mut form = schedule::shuffle(linear, &mut rng, false);
			schedule::rethread(&mut form);
			s.unordered += 1;
			s.unordered_changed += usize::from(!check(&form, "unordered", s)?);
		}
	}
	Ok(())
}

/// For each kind of damage: how many were made, and how many the verifier refused.
/// Accepted ones are run; those that behave differently are holes in the verifier.
pub fn attack(program: &VerifiedProgram, linear: &LProgram, qubits: usize, rounds: usize) -> Vec<[usize; 4]> {
	let raw = program.clone().into_unverified();
	let facts = Facts::new(&raw);
	let mut rng = Rng(0xdead_beef_cafe_f00d ^ linear.next as u64);
	let limits = InterpreterLimits { steps: 600_000, call_frames: 16, storage_bytes: 1 << 28 };
	let mut table = vec![[0; 4]; super::mutate::KINDS.len()];
	for (kind, row) in table.iter_mut().enumerate() {
		for _ in 0..rounds {
			let Some(broken) = super::mutate::mutate(linear, kind, &mut rng) else { continue };
			row[0] += 1;
			if verify::verify(&broken, Some(&facts)).is_err() {
				row[1] += 1;
				continue;
			}
			let inputs = random_inputs(program, &mut rng, 1);
			let seed = rng.next() | 1;
			let mut a = Sim::new(qubits, seed);
			let mut b = Sim::new(qubits, seed);
			let good = outcome(run::run(program, linear, &mut a, &inputs, limits), &a);
			let bad = outcome(run::run(program, &broken, &mut b, &inputs, limits), &b);
			let error = a.state.iter().zip(&b.state).map(|(a, b)| (a - b).norm()).fold(0.0, f64::max);
			row[if good == bad && error < 1e-9 { 2 } else { 3 }] += 1;
		}
	}
	table
}
