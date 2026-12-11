//! PROTOTYPE scenario run. Prints Markdown; `RESULTS.md` is a saved copy.
use preparation_shape::a_requests::{NATIVE_KINDS, Shaped as _};
use preparation_shape::sites::a::AdmitPlan as _;
use preparation_shape::domain::*;
use preparation_shape::sites::{a, b, c};
use std::collections::BTreeMap;
use std::sync::Arc;

fn region_plan() -> RegionPlan {
	let u = NumericalOperator::dense(2);
	let d = NumericalOperator::diagonal(3);
	let damping: Kraus = Arc::from(vec![NumericalOperator::dense(1), NumericalOperator::dense(1)]);
	let inner = OracleFragment::new(2, vec![Operation::Numerical {
		matrix: NumericalOperator::dense(1),
		targets: vec![0],
		controls: vec![(1, true)],
	}]);
	let body = OracleFragment::new(3, vec![
		Operation::Numerical { matrix: u.clone(), targets: vec![0, 1], controls: vec![] },
		Operation::Oracle { fragment: inner, targets: vec![0, 1], controls: vec![(2, false)] },
	]);
	RegionPlan {
		num_qubits: 6,
		num_bits: 2,
		provenance_bytes: 512,
		instructions: vec![
			Operation::Gate { targets: vec![0], controls: vec![(1, true)] },
			Operation::Numerical { matrix: u.clone(), targets: vec![0, 1], controls: vec![] },
			Operation::Numerical { matrix: u.clone(), targets: vec![2, 3], controls: vec![] }, // same variant
			Operation::Numerical { matrix: u.clone(), targets: vec![0, 1], controls: vec![(5, false)] }, // new profile
			Operation::Numerical { matrix: d, targets: vec![0, 1, 2], controls: vec![] },
			Operation::Channel { kraus: damping.clone(), targets: vec![4] },
			Operation::Channel { kraus: damping, targets: vec![5] }, // same channel
			Operation::Reset { qubit: 0 },
			Operation::Reset { qubit: 1 }, // same reset map
			Operation::Measure { qubit: 2, bit: 0 },
			Operation::Conditional {
				bit: 0,
				expected: true,
				operation: Box::new(Operation::Numerical { matrix: u, targets: vec![0, 1], controls: vec![] }),
			},
			Operation::Oracle { fragment: body.clone(), targets: vec![0, 1, 2], controls: vec![] },
			Operation::Oracle { fragment: body.adjoint(), targets: vec![0, 1, 2], controls: vec![(4, true)] },
		],
	}
}
fn coherent_plan(width: usize) -> RegionPlan {
	RegionPlan {
		num_qubits: width,
		num_bits: 0,
		provenance_bytes: 64,
		instructions: vec![Operation::Numerical { matrix: NumericalOperator::dense(1), targets: vec![0], controls: vec![] }],
	}
}
fn program(with_channel: bool) -> Program {
	let m = NumericalOperator::dense(1);
	let mut payloads = BTreeMap::new();
	payloads.insert(0, QuantumPayload::Matrix { matrix: m.clone(), control_states: Arc::from(vec![true]) });
	payloads.insert(1, QuantumPayload::Matrix { matrix: m.clone(), control_states: Arc::from(vec![true]) });
	if with_channel {
		payloads.insert(2, QuantumPayload::Channel { kraus: Arc::from(vec![NumericalOperator::dense(1)]) });
	}
	let capture = OracleFragment::new(2, vec![Operation::Numerical { matrix: m, targets: vec![0], controls: vec![(1, true)] }]);
	let mut oracle_captures = BTreeMap::new();
	oracle_captures.insert(7, capture.clone());
	oracle_captures.insert(8, OracleFragment::new(1, vec![])); // unreachable
	let mut static_gates = BTreeMap::new();
	static_gates.insert(0, GateRequest { targets: vec![0], controls: vec![] });
	Program {
		num_qubits: 4,
		ir_bytes: 2048,
		source_bytes: 300,
		payloads,
		oracle_captures,
		reachable_captures: vec![7],
		static_gates,
		has_reset: true,
	}
}
fn h(title: &str) {
	println!("\n## {title}\n");
}
fn log() {
	let log = take_native_log();
	if log.is_empty() {
		println!("native calls: *(none)*");
	} else {
		println!("native calls: `{}`", log.join("` → `"));
	}
}

fn main() {
	println!("# Preparation ledger and stamp: scenario run\n");
	println!("PROTOTYPE output. Native handles are fakes that report QuEST's layout bytes.");

	// ------------------------------------------------------------------ A1
	h("A1. One walk: per-kind estimate against QuEST's layout");
	let env = RuntimeResources::new("env", 1 << 24);
	let admitted = env.admit_plan(region_plan(), &env.preparation_inputs().unwrap()).unwrap();
	let estimate = admitted.estimate().clone();
	let region = admitted.materialize().unwrap();
	take_native_log();
	let actual = region.pools().actual();
	println!("| kind | requested (deduplicated) | estimate B | materialized | layout B | estimate ≥ layout |");
	println!("|---|---|---|---|---|---|");
	for kind in NATIVE_KINDS {
		let e = estimate.kinds.get(&kind).copied().unwrap_or_default();
		let a = actual[&kind];
		println!("| {kind:?} | {} | {} | {} | {} | {} |", e.count, e.bytes, a.count, a.bytes, e.bytes >= a.bytes);
	}
	for (kind, entry) in &estimate.kinds {
		if !NATIVE_KINDS.contains(kind) {
			println!("| {kind:?} | {} | {} | – | – | – |", entry.count, entry.bytes);
		}
	}
	println!("\nreserved: {} B (allocated in env: {} B)", region.retained_bytes(), env.allocated_bytes());
	println!("\nMatrix variants: `u` (one profile, three uses), `u` with a zero control, `d`, plus the oracle bodies' variants (the body's `u` under two outer profiles, the nested 1-qubit matrix under two nested profiles); repeats share one id. One Kraus channel serves both channel instructions, and one reset map serves both resets. Today `PreparedRegion` allocates one channel per instruction and one map per reset.");
	drop(region);

	// ------------------------------------------------------------------ A2
	h("A2. Budget exceeded: rejected inside the walk, before any native call");
	let small = RuntimeResources::new("small", 4_000);
	let result = small.admit_plan(region_plan(), &small.preparation_inputs().unwrap()).map(|_| ());
	println!("result: `{result:?}`; allocated after: {} B", small.allocated_bytes());
	log();

	// ------------------------------------------------------------------ A3
	h("A3. Fingerprint policy rejected before the walk");
	let mut inputs = env.preparation_inputs().unwrap();
	inputs.fingerprint.flush_to_zero = true;
	println!("result: `{:?}`", env.admit_plan(region_plan(), &inputs).map(|_| ()));
	log();

	// ------------------------------------------------------------------ A4
	h("A4. Run admission rejects before any mutation (both register types)");
	let other = RuntimeResources::new("other", 1 << 24);
	let mut region = env.admit_plan(region_plan(), &env.preparation_inputs().unwrap()).unwrap().materialize().unwrap();
	take_native_log();
	let cases: Vec<(&str, Result<()>)> = vec![
		("other environment", {
			let mut r = other.density_matrix(6).unwrap();
			region.run(&mut r)
		}),
		("wrong width", {
			let mut r = env.density_matrix(5).unwrap();
			region.run(&mut r)
		}),
		("state vector, density required (channel requested)", {
			let mut r = env.state_vector(6).unwrap();
			region.run(&mut r)
		}),
		("fingerprint changed", {
			set_native_fingerprint(Fingerprint { validation_epsilon: 1e-10, ..Fingerprint::GOOD });
			let mut r = env.density_matrix(6).unwrap();
			let out = region.run(&mut r);
			set_native_fingerprint(Fingerprint::GOOD);
			out
		}),
	];
	let created = take_native_log();
	println!("| case | result |\n|---|---|");
	for (case, result) in cases {
		println!("| {case} | `{result:?}` |");
	}
	println!("\nnative calls across all four: `{}` (register creation only, no mutation)", created.join("` → `"));
	let mut r = env.density_matrix(6).unwrap();
	take_native_log();
	println!("\nadmitted run on a 6-qubit density matrix: `{:?}`", region.run(&mut r));
	log();
	drop(region);

	// ------------------------------------------------------------------ A5
	h("A5. One run admission per owner tree");
	let mut transform = a::PreparedTransform::prepare(&env, coherent_plan(3), Some(coherent_plan(3))).unwrap();
	let mut register = env.state_vector(3).unwrap();
	take_native_log();
	let before = native_fingerprint_reads();
	println!("run: `{:?}`", transform.run(&mut register));
	println!("fingerprint reads during the run: {} (today: one per `admit_run`, so two)", native_fingerprint_reads() - before);
	log();
	drop(transform);
	println!("\nA continuation of another width is rejected at preparation, not at run: `{:?}`", a::PreparedTransform::prepare(&env, coherent_plan(3), Some(coherent_plan(4))).map(|_| ()));
	log();

	// ------------------------------------------------------------------ A6
	h("A6. Collective caller: admission in the step, materialize after the commit point");
	take_native_log();
	let mut prepared = a::CollectivePreparedProgram::prepare(&env, coherent_plan(3)).unwrap();
	log();
	let mut register = CollectiveRegister { inner: env.state_vector(3).unwrap(), id: 1 };
	take_native_log();
	println!("\nrun: `{:?}`", prepared.run(&mut register));
	log();
	let mut wrong = CollectiveRegister { inner: env.state_vector(4).unwrap(), id: 2 };
	take_native_log();
	println!("\nrun on a 4-qubit register: `{:?}`", prepared.run(&mut wrong));
	log();
	drop(prepared);

	// ------------------------------------------------------------------ A7
	h("A7. `Environment::prepare` → `run_with_limits`");
	let environment = Environment { resources: RuntimeResources::new("env", 1 << 24) };
	use a::Prepare as _;
	let mut program_a = environment.prepare(program(true)).unwrap();
	let actual = program_a.pools().actual();
	println!("retained: {} B; materialized: {}", program_a.retained_bytes(), actual.iter().map(|(k, e)| format!("{k:?}×{}", e.count)).collect::<Vec<_>>().join(", "));
	take_native_log();
	let mut sv = environment.resources.state_vector(4).unwrap();
	println!("\nstate vector, program holds a channel payload: `{:?}`", program_a.run_with_limits(&mut sv, a::InterpreterLimits { storage_bytes: 4096 }).map(|o| o.steps));
	let mut dm = environment.resources.density_matrix(4).unwrap();
	take_native_log();
	println!("density matrix: `{:?}`", program_a.run_with_limits(&mut dm, a::InterpreterLimits { storage_bytes: 4096 }).map(|o| o.steps));
	log();

	// ------------------------------------------------------------------ A8
	h("A8. `sample_zeroed`: environment-only run admission before storage, seeding and registers");
	set_native_fingerprint(Fingerprint { validation_epsilon: 1e-10, ..Fingerprint::GOOD });
	take_native_log();
	println!("fingerprint changed: `{:?}`", program_a.sample_zeroed(3, &[1, 2]).map(|r| r.len()));
	log();
	set_native_fingerprint(Fingerprint::GOOD);
	let before = native_fingerprint_reads();
	println!("\nthree shots: `{:?}`", program_a.sample_zeroed(3, &[1, 2]).map(|r| r.len()));
	println!("fingerprint reads: {} (today: 1 + one per shot = 4)", native_fingerprint_reads() - before);
	take_native_log();
	drop(program_a);

	// ------------------------------------------------------------------ A9
	h("A9. Measured entries: `ReplayGateExecutor::with_resources` and a growth site");
	let before = env.allocated_bytes();
	let executor = a::ReplayGateExecutor::with_resources(&env, 6).unwrap();
	println!("reserved upper bound {} B, shrunk to measured {} B; env grew by {} B", 6 * (3 * 4 + 8) + 4, executor.retained_bytes(), env.allocated_bytes() - before);
	let _ = executor.stamp();
	drop(executor);
	let targets = a::weighted_targets(&env, &[0, 1, 2], &[3, 4]).unwrap();
	println!("\n`prepare_matching_lcu` targets as their own entry: {:?}, {} B", *targets, targets.bytes());
	drop(targets);
	let before = env.allocated_bytes();
	let grew = preparation_shape::a_requests::Measured::new(&env, 8, || Ok(vec![0_u64; 4]));
	println!("\nupper bound too small (8 B for 32 B): `{:?}`; env back to {} B (was {before} B)", grew.map(|m| m.bytes()), env.allocated_bytes());

	// ------------------------------------------------------------------ B
	h("B1. Design B: the walk runs twice; the second run is past the commit point");
	let w0 = preparation_shape::b_visitor::WALKS.with(std::cell::Cell::get);
	take_native_log();
	let mut region_b = b::collective_prepare(&env, region_plan()).unwrap();
	println!("walks: {}", preparation_shape::b_visitor::WALKS.with(std::cell::Cell::get) - w0);
	log();
	println!("\nretained (B): {} B", region_b.retained_bytes());
	let mut dm = env.density_matrix(6).unwrap();
	take_native_log();
	println!("run: `{:?}`", region_b.run(&mut dm));
	take_native_log();
	let mut cr = CollectiveRegister { inner: env.state_vector(6).unwrap(), id: 3 };
	take_native_log();
	println!("collective run on a state vector (channel needs density): `{:?}`", b::collective_run(&mut region_b, &mut cr));
	log();
	drop(region_b);
	let mut program_b = b::prepare(&environment, program(false)).unwrap();
	take_native_log();
	println!("\n`Environment::prepare` (B): retained {} B; `sample_zeroed`: `{:?}`", program_b.retained_bytes(), program_b.sample_zeroed(2, &[1]));
	let mut sv = environment.resources.state_vector(4).unwrap();
	println!("`run_with_limits`: `{:?}`", program_b.run_with_limits(&mut sv));
	take_native_log();
	let executor_b = b::ReplayGateExecutor::with_resources(&env, 6).unwrap();
	println!("measured (explicit `shrink_to`): {} B", executor_b.retained_bytes());
	drop((program_b, executor_b));

	// ------------------------------------------------------------------ C
	h("C1. Design C: the shell");
	take_native_log();
	let mut region_c = c::collective_prepare(&env, region_plan()).unwrap();
	log();
	let mut dm = env.density_matrix(6).unwrap();
	println!("\nretained (C): {} B; run: `{:?}`", region_c.retained_bytes(), region_c.run(&mut dm));
	let mut program_c = c::prepare(&environment, program(true)).unwrap();
	let mut dm4 = environment.resources.density_matrix(4).unwrap();
	println!("`Environment::prepare` (C): retained {} B; run: `{:?}`; sample: `{:?}`", program_c.retained_bytes(), program_c.run_with_limits(&mut dm4), program_c.sample_zeroed(2, &[1]));
	take_native_log();
	let _ = dm4.shape();
	drop((region_c, program_c));
	println!("\nenv allocated at exit: {} B (stub registers are not charged)", env.allocated_bytes());
}
