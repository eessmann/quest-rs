//! Shared inputs for dense and native comparisons. The last routine is the
//! entry point. Qubit zero is the least significant bit.

mod reference;
use num_complex::Complex64 as C;
use proptest::{
	prelude::RngExt,
	test_runner::{RngAlgorithm, TestRng},
};
pub use reference::{apply, columns, compare};
use std::f64::consts::PI;

pub fn cases() -> impl Iterator<Item = Case> {
	[controlled_phase(), selected_conjugation()]
		.into_iter()
		.chain((0..32).map(seeded))
}

fn exact_routine(rng: &mut TestRng, phase_quarters: i8) -> Routine {
	use Action::{H, S, X};
	Routine {
		width: 1,
		phase_quarters,
		body: (0..rng.random_range(1..=4))
			.map(|_| {
				Operation::on(
					match rng.random_range(0..3) {
						0 => X,
						1 => S,
						_ => H,
					},
					[0],
				)
			})
			.collect(),
	}
}

#[expect(clippy::arithmetic_side_effects, reason = "Complex conjugate pairs")]
fn numerical_matrix(rng: &mut TestRng) -> [[C; 2]; 2] {
	let (sin, cos) = rng.random_range(-PI..PI).sin_cos();
	let a = C::from_polar(cos, rng.random_range(-PI..PI));
	let b = C::from_polar(sin, rng.random_range(-PI..PI));
	[[a, b], [-b.conj(), a.conj()]]
}

// Each seed gets a fresh generator, so a failing case can be replayed alone.
// Definitions 0 and 1 are shared by the conjugation, select and ordinary calls.
// The outside of each conjugation is exact (routine 0).
fn seeded(seed: u8) -> Case {
	use Action::{Call, Conjugation, Numerical, Select};
	let mut rng = TestRng::from_seed(RngAlgorithm::ChaCha, &[seed; 32]);
	let [p0, p1, p2, p3, p4] = std::array::from_fn(|_| rng.random_range(-4..=4));
	let exact = exact_routine(&mut rng, p0);
	let numerical = Routine {
		width: 1,
		phase_quarters: p1,
		body: vec![Operation::on(Numerical(numerical_matrix(&mut rng)), [0])],
	};
	let mut conjugation = Routine {
		width: 1,
		phase_quarters: p2,
		body: vec![
			Operation::on(
				Conjugation {
					outside: 0,
					middle: 1,
				},
				[0],
			),
			Operation::on(
				Call {
					routine: rng.random_range(0..=1),
					adjoint: rng.random(),
					repeats: rng.random_range(0..=3),
				},
				[0],
			),
		],
	};
	if rng.random() {
		conjugation.body.reverse();
	}
	let other = rng.random_range(0..=1);
	let (zero, one) = if rng.random() { (2, other) } else { (other, 2) };
	let select = Routine {
		width: 2,
		phase_quarters: p3,
		body: vec![
			Operation::on(Select { zero, one }, [0, 1]),
			Operation::on(
				Call {
					routine: 1,
					adjoint: rng.random(),
					repeats: 1,
				},
				[1],
			)
			.controlled([(0, rng.random())]),
		],
	};
	let mut wires = [0, 1, 2, 3];
	wires.sort_by_cached_key(|_| rng.random::<u32>());
	let [x, y, z, w] = wires;
	let sign: bool = rng.random();
	let skipped = Call {
		routine: 1,
		adjoint: false,
		repeats: 0,
	};
	let entry = Routine {
		width: 4,
		phase_quarters: p4,
		body: vec![
			Operation::on(
				Call {
					routine: 3,
					adjoint: true,
					repeats: rng.random_range(2..=3),
				},
				[x, y],
			)
			.controlled([(z, sign), (w, !sign)]),
			Operation::on(skipped, [w]),
			Operation::on(
				Call {
					routine: 3,
					adjoint: false,
					repeats: 1,
				},
				[z, x],
			)
			.controlled([(y, rng.random())]),
		],
	};
	Case {
		routines: vec![exact, numerical, conjugation, select, entry],
		input: (0..16)
			.map(|_| C::from_polar(0.25, rng.random_range(-PI..PI)))
			.collect(),
	}
}

#[derive(Debug, PartialEq)]
pub struct Case {
	pub routines: Vec<Routine>,
	pub input: Vec<C>,
}

pub fn controlled_phase() -> Case {
	let half = C::new(0.5, 0.0);
	let zero = C::default();
	Case {
		routines: vec![
			Routine {
				width: 1,
				phase_quarters: 2,
				body: vec![],
			},
			Routine {
				width: 3,
				phase_quarters: 0,
				body: vec![
					Operation::on(
						Action::Call {
							routine: 0,
							adjoint: false,
							repeats: 1,
						},
						[1],
					)
					.controlled([(0, true), (2, false)]),
				],
			},
		],
		input: vec![half, half, zero, half, zero, zero, zero, half],
	}
}

pub fn selected_conjugation() -> Case {
	Case {
		routines: vec![
			Routine::single(1, Operation::on(Action::S, [0])),
			Routine::single(1, Operation::on(Action::X, [0])),
			Routine::single(
				1,
				Operation::on(
					Action::Conjugation {
						outside: 0,
						middle: 1,
					},
					[0],
				),
			),
			Routine::single(2, Operation::on(Action::Select { zero: 2, one: 1 }, [0, 1])),
			Routine::single(
				2,
				Operation::on(
					Action::Call {
						routine: 3,
						adjoint: false,
						repeats: 1,
					},
					[1, 0],
				),
			),
		],
		input: vec![C::new(0.5, 0.0); 4],
	}
}

#[derive(Debug, PartialEq)]
pub struct Routine {
	pub width: usize,
	/// Exact multiple of π/4.
	pub phase_quarters: i8,
	pub body: Vec<Operation>,
}

impl Routine {
	fn single(width: usize, op: Operation) -> Self {
		Self {
			width,
			phase_quarters: 0,
			body: vec![op],
		}
	}
}

#[derive(Debug, PartialEq)]
pub struct Operation {
	pub action: Action,
	pub targets: Vec<usize>,
	/// (qubit, required bit), in the order given by the caller.
	pub controls: Vec<(usize, bool)>,
}

impl Operation {
	pub fn on(action: Action, targets: impl Into<Vec<usize>>) -> Self {
		Self {
			action,
			targets: targets.into(),
			controls: vec![],
		}
	}

	pub fn controlled(mut self, controls: impl Into<Vec<(usize, bool)>>) -> Self {
		self.controls = controls.into();
		self
	}
}

#[derive(Debug, PartialEq)]
pub enum Action {
	H,
	X,
	S,
	/// Entries in row order.
	Numerical([[C; 2]; 2]),
	Call {
		routine: usize,
		adjoint: bool,
		repeats: u8,
	},
	Conjugation {
		outside: usize,
		middle: usize,
	},
	/// The final target is the selector. The others are the routine arguments.
	Select {
		zero: usize,
		one: usize,
	},
}
