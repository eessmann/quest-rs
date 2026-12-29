//! Compute dense matrices from definitions, with no execution or compiler dependencies.
#![expect(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "Direct complex matrix arithmetic on fixtures with at most 16 basis states"
)]

use super::{Action, Operation, Routine};
use googletest::prelude::*;
use num_complex::Complex64 as C;
use std::f64::consts::FRAC_PI_4;

const ZERO: C = C::new(0.0, 0.0);
const ONE: C = C::new(1.0, 0.0);

/// Each inner vector is a whole basis column.
struct Matrix(Vec<Vec<C>>);

impl Matrix {
	fn new(size: usize, entry: impl Fn(usize, usize) -> C) -> Self {
		Self(
			(0..size)
				.map(|c| (0..size).map(|r| entry(r, c)).collect())
				.collect(),
		)
	}

	fn identity(size: usize) -> Self {
		Self::new(size, |r, c| if r == c { ONE } else { ZERO })
	}

	// The entry <r|U|c> vanishes if any spectator bit changes.
	fn embed(&self, op: &Operation, size: usize) -> Self {
		let mask = op.targets.iter().fold(0, |m, q| m | (1 << q));
		let local = |basis: usize| {
			op.targets
				.iter()
				.enumerate()
				.fold(0usize, |bits, (i, q)| bits | (((basis >> q) & 1) << i))
		};
		assert_eq!(self.0.len(), 1 << op.targets.len());
		Self::new(size, |r, c| {
			if !op
				.controls
				.iter()
				.all(|&(q, bit)| (c >> q) & 1 == usize::from(bit))
			{
				if r == c { ONE } else { ZERO }
			} else if (r ^ c) & !mask != 0 {
				ZERO
			} else {
				self.0[local(c)][local(r)]
			}
		})
	}

	// The selector is the high local bit, so its two choices form a direct sum.
	fn select(zero: &Self, one: &Self) -> Self {
		let n = zero.0.len();
		assert_eq!(n, one.0.len());
		Self::new(n * 2, |r, c| match (r < n, c < n) {
			(true, true) => zero.0[c][r],
			(false, false) => one.0[c - n][r - n],
			_ => ZERO,
		})
	}

	fn adjoint(&self) -> Self {
		Self::new(self.0.len(), |r, c| self.0[r][c].conj())
	}

	fn power(&self, count: u8) -> Self {
		(0..count).fold(Self::identity(self.0.len()), |acc, _| self.times(&acc))
	}

	fn times(&self, rhs: &Self) -> Self {
		let n = self.0.len();
		assert_eq!(n, rhs.0.len());
		Self::new(n, |r, c| (0..n).map(|k| self.0[k][r] * rhs.0[c][k]).sum())
	}
}

/// One full matrix per definition, in dependency order. No controls or
/// modifiers are passed down to a child.
#[expect(clippy::expect_used, reason = "An empty fixture is a test error")]
pub fn columns(program: &[Routine]) -> Vec<Vec<C>> {
	let mut definitions = Vec::new();
	for routine in program {
		definitions.push(define(routine, &definitions));
	}
	definitions.pop().expect("program has an entry").0
}

fn define(routine: &Routine, definitions: &[Matrix]) -> Matrix {
	let size = 1 << routine.width;
	let mut product = Matrix::identity(size);
	for op in &routine.body {
		let local = match op.action {
			Action::Select { zero, one } => Matrix::select(&definitions[zero], &definitions[one]),
			Action::Conjugation { outside, middle } => {
				let v = &definitions[outside];
				v.adjoint().times(&definitions[middle]).times(v)
			}
			Action::Numerical(rows) => Matrix::new(2, |r, c| rows[r][c]),
			Action::Call {
				routine,
				adjoint,
				repeats,
			} => {
				let power = definitions[routine].power(repeats);
				if adjoint { power.adjoint() } else { power }
			}
			Action::H => Matrix::new(2, |r, c| {
				let h = std::f64::consts::FRAC_1_SQRT_2;
				C::new(if r == 1 && c == 1 { -h } else { h }, 0.0)
			}),
			Action::X => Matrix(vec![vec![ZERO, ONE], vec![ONE, ZERO]]),
			Action::S => Matrix(vec![vec![ONE, ZERO], vec![ZERO, C::i()]]),
		};
		product = local.embed(op, size).times(&product);
	}
	let phase = C::from_polar(1.0, f64::from(routine.phase_quarters) * FRAC_PI_4);
	Matrix::new(size, |r, c| phase * product.0[c][r])
}

/// Compute the output for a superposition using the completed basis columns.
pub fn apply(columns: &[Vec<C>], input: &[C]) -> Vec<C> {
	assert_eq!(columns.len(), input.len());
	(0..input.len())
		.map(|row| columns.iter().zip(input).map(|(col, x)| col[row] * x).sum())
		.collect()
}

/// Compare full complex amplitudes, including the phase of each column.
pub fn compare(expected: &[Vec<C>], actual: &[Vec<C>], tolerance: f64) -> googletest::Result<()> {
	verify_eq!(actual.len(), expected.len())?;
	for (column, (want, got)) in expected.iter().zip(actual).enumerate() {
		verify_eq!(got.len(), want.len()).with_failure_message(|| format!("column {column}"))?;
		for (row, (a, b)) in want.iter().zip(got).enumerate() {
			verify_le!((a - b).norm(), tolerance).with_failure_message(|| {
				format!("column {column}, row {row}: expected {a}, got {b}")
			})?;
		}
	}
	Ok(())
}
