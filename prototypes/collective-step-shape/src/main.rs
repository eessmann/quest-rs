//! PROTOTYPE: drive the rewritten call sites through the contract's scenarios
//! (#5's P1-P10) on four simulated ranks, once per shape. Prints Markdown.
use collective_step_shape::domain::*;
use collective_step_shape::protocol::Sequence;
use collective_step_shape::scoped::teardown;
use collective_step_shape::sim::{Aborted, Comm, Hung, World};
use collective_step_shape::sites::{a_scoped as a, b_session as b, c_builder as c};
use std::cell::Cell;
use std::fmt::Display;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

const RANKS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
	A,
	B,
	C,
}
const ALL: &[Shape] = &[Shape::A, Shape::B, Shape::C];
impl Shape {
	const fn name(self) -> &'static str {
		match self {
			Self::A => "A scoped",
			Self::B => "B session",
			Self::C => "C builder",
		}
	}
}

macro_rules! dispatch {
	($shape:expr, $f:ident($($arg:expr),*)) => {
		match $shape {
			Shape::A => a::$f($($arg),*).map(drop),
			Shape::B => b::$f($($arg),*).map(drop),
			Shape::C => c::$f($($arg),*).map(drop),
		}
	};
}

fn show<E: Display>(result: std::result::Result<(), E>) -> String {
	match result {
		Ok(()) => "Ok".into(),
		Err(e) => format!("Err: {e}"),
	}
}

fn scenario(
	title: &str,
	note: &str,
	shapes: &[Shape],
	faults: impl Fn(usize) -> Faults + Sync,
	body: impl Fn(Shape, &CollectiveEnvironment<'_>) -> String + Sync,
) {
	println!("\n## {title}\n\n{note}\n");
	println!("| shape | rank | agreements | outcome |\n|---|---|---|---|");
	for &shape in shapes {
		let world = World::new(RANKS);
		let rows: Vec<(String, usize)> = std::thread::scope(|s| {
			let handles: Vec<_> = (0..RANKS)
				.map(|rank| {
					let world = world.clone();
					let (faults, body) = (&faults, &body);
					s.spawn(move || {
						let f = faults(rank);
						let budget = f.budget.unwrap_or(1 << 20);
						set_faults(f);
						let comm = Comm::new(rank, world);
						let op_rounds = Cell::new(None);
						let outcome = catch_unwind(AssertUnwindSafe(|| {
							let env = CollectiveEnvironment::new(&comm, budget);
							let text = body(shape, &env);
							op_rounds.set(Some(comm.rounds.get()));
							drop(env);
							teardown(&comm);
							text
						}));
						let rounds = op_rounds.get().unwrap_or_else(|| comm.rounds.get());
						match outcome {
							Ok(text) => (text, rounds),
							Err(p) if p.is::<Aborted>() => ("✖ ended by job abort".into(), rounds),
							Err(p) => match p.downcast::<Hung>() {
								Ok(h) => (format!("⏸ stalled: {}", h.0), rounds),
								Err(p) => resume_unwind(p),
							},
						}
					})
				})
				.collect();
			handles.into_iter().map(|h| h.join().unwrap()).collect()
		});
		for (rank, (text, rounds)) in rows.iter().enumerate() {
			println!("| {} | {rank} | {rounds} | {text} |", shape.name());
		}
		for line in world.log.lock().unwrap().iter() {
			println!("| {} | log | | `{line}` |", shape.name());
		}
	}
}

fn none(_: usize) -> Faults {
	Faults::default()
}
fn on(rank: usize, faults: Faults) -> impl Fn(usize) -> Faults + Sync {
	move |r| {
		if r == rank {
			faults.clone()
		} else {
			Faults::default()
		}
	}
}

fn program() -> Program {
	Program {
		ir_bytes: 256,
		source_bytes: 128,
	}
}

fn lcu(shape: Shape, env: &CollectiveEnvironment<'_>, limits: MatchingLcuLimits) -> String {
	let child = |k: u64| Child {
		environment: env,
		count: QubitCount(6),
		targets: vec![0, 1, 2, 3],
		header: MatchingHeader {
			rows: 16,
			record_digest: 0xfeed + k,
		},
		id: Sequence(100 + k),
	};
	let terms = || {
		(0..4)
			.map(|k| (Complex64 { re: 0.5, im: 0.0 }, child(k)))
			.collect()
	};
	show(dispatch!(
		shape,
		prepare_matching_lcu(env, terms(), vec![4, 5], limits)
	))
}

fn main() {
	println!("# Collective step shapes: scenario results\n");
	println!(
		"{RANKS} simulated ranks. \"agreements\" counts fixed-size reductions this rank joined in the operation (teardown excluded)."
	);

	scenario(
		"state_vector: happy path",
		"Handshake, `count` equality and admission ride on one agreement (today: `begin` ≈ 8 rounds + 1).",
		ALL,
		none,
		|s, env| show(dispatch!(s, state_vector(env, QubitCount(3)))),
	);
	scenario(
		"P1 · one rank's admission fails (state_vector)",
		"Rank 2's budget is 64 bytes; a 3-qubit register needs 128.",
		ALL,
		on(
			2,
			Faults {
				budget: Some(64),
				..Faults::default()
			},
		),
		|s, env| show(dispatch!(s, state_vector(env, QubitCount(3)))),
	);
	scenario(
		"P9 · common arguments differ (state_vector)",
		"Rank 1 asks for 4 qubits, the others for 3.",
		ALL,
		none,
		|s, env| {
			let count = QubitCount(if env.comm.rank == 1 { 4 } else { 3 });
			show(dispatch!(s, state_vector(env, count)))
		},
	);
	scenario(
		"P3 · operation mismatch at the handshake",
		"Rank 3 calls `prepare` while the others call `state_vector`. Same engine in every shape, so shown once.",
		&[Shape::A],
		none,
		|_, env| {
			if env.comm.rank == 3 {
				show(a::prepare(env, program()).map(drop))
			} else {
				show(a::state_vector(env, QubitCount(3)).map(drop))
			}
		},
	);
	scenario(
		"P4 · native failure after the commit point (state_vector)",
		"QuEST's allocation fails on rank 0 after the collective allocation.",
		ALL,
		on(
			0,
			Faults {
				native_fails: true,
				..Faults::default()
			},
		),
		|s, env| show(dispatch!(s, state_vector(env, QubitCount(3)))),
	);
	scenario(
		"P10 · after a rejection, the next step succeeds",
		"Rank 2's budget is 64 bytes: 3 qubits are rejected, then 2 qubits (64 bytes) succeed.",
		ALL,
		on(
			2,
			Faults {
				budget: Some(64),
				..Faults::default()
			},
		),
		|s, env| {
			let first = show(dispatch!(s, state_vector(env, QubitCount(3))));
			let second = show(dispatch!(s, state_vector(env, QubitCount(2))));
			format!("{first} → {second}")
		},
	);
	scenario(
		"prepare: happy path",
		"Today: `begin` + 10 `agree_result` + 2 `equal`. Here every check before `materialize` is local, so one agreement.",
		ALL,
		none,
		|s, env| show(dispatch!(s, prepare(env, program()))),
	);
	scenario(
		"P9 · payloads differ (prepare)",
		"Rank 1 encodes a different plan payload.",
		ALL,
		on(
			1,
			Faults {
				payload_differs: true,
				..Faults::default()
			},
		),
		|s, env| show(dispatch!(s, prepare(env, program()))),
	);
	scenario(
		"matching-LCU preparation: happy path",
		"Two phases: the CPU constructor, then a node check on the maximum peak. Today ≈ 100 + 12·ranks + 8·compiled events rounds.",
		ALL,
		none,
		|s, env| lcu(s, env, MatchingLcuLimits::default()),
	);
	scenario(
		"Common rejection in phase 2 (matching LCU)",
		"Rank 3's peak is 40 MiB; with 2 ranks per node that exceeds the 64 MiB node budget. Every rank sees the same maximum, so every rank fails the same local check and keeps the same cause.",
		ALL,
		on(
			3,
			Faults {
				peak: Some(40 << 20),
				..Faults::default()
			},
		),
		|s, env| lcu(s, env, MatchingLcuLimits::default()),
	);
	scenario(
		"P2 / issue #2 · a local `?` after an agreement (matching LCU)",
		"Rank 1 fails locally in phase 2, while its peers head for the last agreement. A: the step casts rank 1's \"no\" vote. B: the session's destructor does. C: the failing code can only sit inside a phase closure, so A's mechanism applies.",
		ALL,
		on(
			1,
			Faults {
				fail_between_phases: true,
				..Faults::default()
			},
		),
		|s, env| lcu(s, env, MatchingLcuLimits::default()),
	);
	scenario(
		"B leaks its session (`mem::forget`)",
		"Rank 1 forgets its open session in phase 2. Nothing casts its vote: its peers wait in the last agreement until rank 1 reaches its next step (here teardown), which finds the session still open and aborts.",
		&[Shape::B],
		on(
			1,
			Faults {
				forget_session: true,
				..Faults::default()
			},
		),
		|s, env| lcu(s, env, MatchingLcuLimits::default()),
	);
	scenario(
		"project: a `&mut self` call site",
		"Admission reads the register, the effect mutates it. C needs the `&mut` threaded through admission's return (the naive form is a `compile_fail` doctest).",
		ALL,
		none,
		|s, env| {
			let projected = match s {
				Shape::A => a::state_vector(env, QubitCount(3))
					.and_then(|mut r| a::project(&mut r, 1, true)),
				Shape::B => b::state_vector(env, QubitCount(3))
					.and_then(|mut r| b::project(&mut r, 1, true)),
				Shape::C => c::state_vector(env, QubitCount(3))
					.and_then(|mut r| c::project(&mut r, 1, true)),
			};
			show(projected)
		},
	);
}
