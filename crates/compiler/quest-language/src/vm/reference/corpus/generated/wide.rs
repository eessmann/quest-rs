//! Exact states for the H and CX workloads. Each real column is a stabilizer
//! state with one signed, occupied basis index to retain its global phase.
//! See wide.md for coverage, limitations and reproduction.

use super::{
	super::{
		C,
		runner::{self, Expected, Observations},
	},
	import,
};
use crate::{
	GateKind,
	vm::{GateRequest, QuantumBackend, RunInputs},
};
use googletest::{Result, prelude::*};
use std::{collections::BTreeMap, io};

fn odd(bits: u64) -> bool {
	bits.count_ones() & 1 != 0
}

// (-1)^negative X^x Z^z, in this order even where the masks overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Generator {
	x: u64,
	z: u64,
	negative: bool,
}

impl Generator {
	fn multiply(&mut self, rhs: Self) {
		self.negative ^= rhs.negative ^ odd(self.z & rhs.x);
		self.x ^= rhs.x;
		self.z ^= rhs.z;
	}

	fn bits(self) -> u128 {
		u128::from(self.x) | (u128::from(self.z) << 64)
	}
}

#[derive(Clone)]
struct Column {
	rows: Vec<Generator>,
	anchor: u64,
	negative: bool,
}

impl Column {
	fn basis(width: usize, anchor: u64) -> Self {
		let rows = (0..width)
			.map(|i| Generator {
				x: 0,
				z: 1 << i,
				negative: anchor & (1 << i) != 0,
			})
			.collect();
		Self {
			rows,
			anchor,
			negative: false,
		}
	}

	// Keep the X masks in echelon form. Their span gives every occupied
	// index relative to the anchor. Pure Z generators constrain support.
	fn echelon(&mut self) -> io::Result<()> {
		let mut pivots = [Generator::default(); 64];
		for row in &mut self.rows {
			while row.x != 0 {
				let bit = usize::try_from(row.x.trailing_zeros()).map_err(io::Error::other)?;
				let pivot = pivots
					.get_mut(bit)
					.ok_or_else(|| io::Error::other("invalid pivot"))?;
				if pivot.x == 0 {
					*pivot = *row;
					break;
				}
				row.multiply(*pivot);
			}
		}
		self.rows.sort_unstable_by_key(|row| row.x.trailing_zeros());
		Ok(())
	}

	fn rank(&self) -> usize {
		self.rows.iter().filter(|row| row.x != 0).count()
	}

	fn sign(&self, basis: u64) -> Option<bool> {
		let (mut index, mut negative) = (self.anchor, self.negative);
		for row in &self.rows {
			let pivot = row.x & row.x.wrapping_neg();
			if (index ^ basis) & pivot != 0 {
				negative ^= row.negative ^ odd(index & row.z);
				index ^= row.x;
			}
		}
		(index == basis).then_some(negative)
	}

	fn hadamard(&mut self, target: u64) {
		// Choose the sum unless the two amplitudes cancel. Then take the
		// difference, whose sign is that of the input with target bit zero.
		let difference = self.sign(self.anchor ^ target) == Some(!self.negative);
		self.negative ^= difference && self.anchor & target != 0;
		self.anchor = (self.anchor & !target) | if difference { target } else { 0 };
		for row in &mut self.rows {
			row.negative ^= row.x & row.z & target != 0;
			let swap = (row.x ^ row.z) & target;
			row.x ^= swap;
			row.z ^= swap;
		}
	}

	fn cx(&mut self, control: u64, target: u64) {
		if self.anchor & control != 0 {
			self.anchor ^= target;
		}
		for row in &mut self.rows {
			if row.x & control != 0 {
				row.x ^= target;
			}
			if row.z & target != 0 {
				row.z ^= control;
			}
		}
	}

	// Reduced echelon form on both masks gives one signed generating set
	// independent of the order in which the gates were executed.
	fn canonical(&self) -> Result<BTreeMap<u128, Generator>> {
		let mut basis = BTreeMap::new();
		for mut row in self.rows.iter().copied() {
			for (&pivot, &other) in &basis {
				if row.bits() & pivot != 0 {
					row.multiply(other);
				}
			}
			let pivot = row.bits() & row.bits().wrapping_neg();
			verify_ne!(pivot, 0)?;
			for other in basis.values_mut() {
				if other.bits() & pivot != 0 {
					other.multiply(row);
				}
			}
			basis.insert(pivot, row);
		}
		Ok(basis)
	}
}

// H and CX are real. With an imaginary column the state is exactly
// (real + i * imaginary) / sqrt(2), even if their supports overlap.
#[derive(Clone)]
struct State {
	real: Column,
	imaginary: Option<Column>,
}

impl State {
	fn amplitude(&self, basis: u64) -> Result<C> {
		let component = |column: &Column| -> Result<f64> {
			let rank = column.rank();
			let exponent = rank
				.checked_add(usize::from(self.imaginary.is_some()))
				.or_fail()?;
			let magnitude = 2f64.powi(i32::try_from(exponent)?).sqrt().recip();
			Ok(match column.sign(basis) {
				None => 0.0,
				Some(false) => magnitude,
				Some(true) => -magnitude,
			})
		};
		Ok(C::new(
			component(&self.real)?,
			self.imaginary.as_ref().map_or(Ok(0.0), component)?,
		))
	}
}

impl QuantumBackend for State {
	type Error = io::Error;

	fn apply_gate(&mut self, gate: GateRequest<'_>) -> io::Result<()> {
		for column in std::iter::once(&mut self.real).chain(&mut self.imaginary) {
			let width = column.rows.len();
			match (gate.gate, gate.targets, gate.controls, gate.parameters) {
				(GateKind::H, &[target], [], []) if target < width => column.hadamard(1 << target),
				(GateKind::Cx, &[target], [control], [])
					if control.positive
						&& target < width
						&& control.qubit < width
						&& control.qubit != target =>
				{
					column.cx(1 << control.qubit, 1 << target);
				}
				_ => return Err(io::Error::other(format!("unsupported wide gate {gate:?}"))),
			}
			column.echelon()?;
		}
		Ok(())
	}

	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}

	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}

	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

impl Observations for State {
	fn check_progress(&self, _: &Self) -> Result<()> {
		// Neither workload samples. Any measurement or reset fails the run.
		Ok(())
	}

	fn check_state(&self, reference: &Self) -> Result<()> {
		let check = |actual: &Column, expected: &Column| -> Result<()> {
			verify_eq!(actual.canonical()?, expected.canonical()?)?;
			verify_eq!(actual.sign(expected.anchor), Some(expected.negative))
		};
		check(&self.real, &reference.real)?;
		match (&self.imaginary, &reference.imaginary) {
			(Some(actual), Some(expected)) => check(actual, expected),
			(None, None) => Ok(()),
			_ => fail!("different imaginary columns"),
		}
	}
}

pub(super) fn compare(
	name: &str,
	source: &str,
	inputs: &RunInputs,
	expected_rank: usize,
) -> Result<usize> {
	let program = crate::vm::reference::comparison(import(name, source)?.into_typed())?;
	let zero = Column::basis(64, 0);
	let starts = vec![
		State {
			real: zero.clone(),
			imaginary: None,
		},
		State {
			real: zero,
			imaginary: Some(Column::basis(64, u64::MAX)),
		},
	];
	let (changed, trials) =
		runner::exercise_with(&program, inputs, &Expected::Complete, &[], 64, starts)
			.with_failure_message(|| name.to_string())?;
	for trial in trials {
		for column in std::iter::once(trial.old.real).chain(trial.old.imaginary) {
			verify_eq!(column.rank(), expected_rank)?;
		}
	}
	Ok(changed)
}

fn run_small<B: QuantumBackend<Error = io::Error>>(source: &str, mut state: B) -> Result<B> {
	let program = crate::vm::reference::comparison(import("small H and CX", source)?.into_typed())?;
	crate::vm::reference::run(
		&program.draft,
		&mut state,
		&RunInputs::default(),
		&[],
		crate::vm::InterpreterLimits::default(),
	)?;
	Ok(state)
}

#[gtest]
fn hadamards_interfere_with_both_parts_of_a_phased_pair() -> Result<()> {
	// H on the low bit, CX and H on the high bit map |00> to
	// (1,1,1,-1)/2 and |11> to (1,-1,-1,-1)/2. The last H takes
	// sums and differences on adjacent pairs.
	let source = "qubit[2] q; h q[0]; cx q[0],q[1]; h q[1]; h q[0];";
	let initial = State {
		real: Column::basis(2, 0),
		imaginary: Some(Column::basis(2, 3)),
	};
	let output = run_small(source, initial)?;
	for (i, (re, im)) in (0..).zip([(0.5, 0.0), (0.0, 0.5), (0.0, -0.5), (0.5, 0.0)]) {
		let value = output.amplitude(i)?;
		verify_that!(value.re, near(re, 2e-15))?;
		verify_that!(value.im, near(im, 2e-15))?;
	}
	Ok(())
}

#[gtest]
fn opposite_global_signs_do_not_compare_equal() -> Result<()> {
	// H CX H acts as CZ. The entire |11> column changes sign while
	// all stabilizers and probabilities remain exactly the same.
	let initial = State {
		real: Column::basis(2, 3),
		imaginary: None,
	};
	let output = run_small("qubit[2] q; h q[1]; cx q[0],q[1]; h q[1];", initial.clone())?;
	for (index, expected) in (0..).zip([0., 0., 0., -1.]) {
		verify_eq!(output.amplitude(index)?, C::from(expected))?;
	}
	verify_true!(output.check_state(&initial).is_err())
}

#[gtest]
fn four_qubit_columns_match_independent_matrix_scattering() -> Result<()> {
	use super::super::Vector;
	let source = "qubit[4] q;
		h q; cx q[2],q[0]; h q[1]; cx q[0],q[3]; h q[0];
		cx q[1],q[2]; h q[3]; cx q[3],q[1]; h q[2]; cx q[2],q[0];";
	for basis in 0..16 {
		let expected = run_small(source, Vector::new(4, basis, 0))?;
		let actual = run_small(
			source,
			State {
				real: Column::basis(4, basis),
				imaginary: None,
			},
		)?;
		let entries = (0..16)
			.map(|i| Ok((i, actual.amplitude(i)?)))
			.collect::<Result<Vec<_>>>()?;
		expected
			.check(&entries)
			.with_failure_message(|| format!("column {basis}"))?;
	}
	Ok(())
}
