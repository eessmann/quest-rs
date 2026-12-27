//! Full columns of a numerical routine from its mathematical definition.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Small fixed complex matrices"
)]
use super::{C, Dense, Mat};
use crate::{
	Angle, MatrixPolicy, Numerical, NumericalOperator, Routine, Unitary,
	quantum::{ControlState, Gate, QuantumRegionBuilder},
	semantic::CompileLimits,
	vm::coherent::tests::{Call, linked, wire},
};
use googletest::prelude::*;
use std::{collections::BTreeMap, f64::consts::FRAC_1_SQRT_2};

#[gtest]
fn nested_matrix_calls_match_every_column_in_both_directions_and_inactive_sectors() -> Result<()> {
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let m = faer::mat![
		[C::ZERO, C::ZERO, C::ONE, C::ZERO],
		[C::I, C::ZERO, C::ZERO, C::ZERO],
		[C::ZERO, C::ZERO, C::ZERO, -C::I],
		[C::ZERO, -C::ONE, C::ZERO, C::ZERO],
	];
	let op = NumericalOperator::from_fn(4, policy, |r, c| m[(r, c)])?;
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	b.numerical(op, &[b.qubit(0)?, b.qubit(1)?], &[])?;
	b.global_phase(Angle::radians(0.375)?, &[])?;
	let middle = Routine::<Numerical>::from_region(&b.finish()?, 0.0, policy, limits)?;
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	let outside = Routine::<Unitary>::from_region(&b.finish()?, limits)?;
	let arm = middle.conjugated_by(&outside, limits)?;
	let choice = arm
		.select(&arm.adjoint().repeat(2)?, limits)?
		.controlled(&[ControlState::Zero], limits)?;
	let checked = linked(&choice, &[3, 0, 1, 2], &[])?;

	// A = H M H exp(3i/8), with H on the low matrix bit (wire 3).
	// Bit 2 bypasses both arms. Bit 1 chooses A or (A†)².
	let h = Mat::from_fn(4, 4, |i, j| {
		C::from(match (i / 2 == j / 2, i & j & 1) {
			(false, _) => 0.0,
			(true, 1) => -FRAC_1_SQRT_2,
			_ => FRAC_1_SQRT_2,
		})
	});
	let a = (&h * &m * &h).map(|v| v * C::cis(0.375));
	let b = a.adjoint() * a.adjoint();
	let local = |x: usize| ((x & 1) << 1) | (x >> 3);
	let expected = Mat::from_fn(16, 16, |i, j| {
		if i & 6 != j & 6 {
			C::ZERO
		} else if j & 4 != 0 {
			C::from(f64::from(i == j))
		} else if j & 2 == 0 {
			a[(local(i), local(j))]
		} else {
			b[(local(i), local(j))]
		}
	});
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	for adjoint in [false, true] {
		for basis in 0..16 {
			let mut backend =
				Dense::from_banks(4, &oracles, &payloads, &[(basis, C::ONE)], false, 0);
			Call {
				operands: &[wire(0), wire(1), wire(2), wire(3)],
				adjoint,
				..Call::default()
			}
			.run(&checked, &mut backend)?;
			let column = Mat::from_fn(16, 1, |i, _| {
				if adjoint {
					expected[(basis, i)].conj()
				} else {
					expected[(i, basis)]
				}
			});
			backend.check(&column)?;
		}
	}
	Ok(())
}
