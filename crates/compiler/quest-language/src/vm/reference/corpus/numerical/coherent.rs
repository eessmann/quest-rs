//! Full columns of a numerical routine from its mathematical definition.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Small fixed complex matrices"
)]
use super::{C, Dense, Mat};
use crate::{
	Angle, MatrixPolicy, Numerical, NumericalOperator, Routine, Unitary,
	quantum::{ControlState, Gate, QuantumRegionBuilder},
	routine::link::{Import, link},
	semantic::CompileLimits,
	ssa::{CallArgument, CallModifiers, InstructionKind as K},
	vm::{InterpreterLimits, RunInputs, direct},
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
	// Route the exact checked qubit tuple through an imported routine.
	// The independent verifier checks the edited call and its actual bank.
	let module = super::super::import("projection", "qubit[4] q; barrier q[3],q[0],q[1],q[2];")?
		.into_typed();
	let base = crate::semantic::linked(module.syntax(), limits)?;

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
		let mut caller = base.program().clone();
		let import = caller.routine_id(caller.routines.len());
		let site = caller
			.blocks
			.iter_mut()
			.flat_map(|b| &mut b.instructions)
			.find(|item| matches!(item.kind, K::Barrier { .. }))
			.or_fail()?;
		site.kind = K::Call {
			region: import,
			arguments: vec![CallArgument::Quantum; 4],
			modifiers: CallModifiers {
				adjoint,
				..CallModifiers::default()
			},
			memory: None,
		};
		let linked = link(
			&caller,
			base.captures(),
			&[Import::new(import, &choice)],
			limits,
		)?;
		let runnable = linked.verified().runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let dispatch = direct::prepared::prepare_dispatch(runnable, limits)?;
		let mut profiles = dispatch
			.matrices()
			.map(|(key, matrix, signs)| (key, matrix.dimension(), signs))
			.collect::<Vec<_>>();
		profiles.sort_unstable();
		let key = linked.verified().reachable_matrices().next().or_fail()?.0;
		verify_eq!(
			profiles,
			[
				(key, 4, [false, false].as_slice()),
				(key, 4, [false, true].as_slice())
			]
		)?;
		let mut zero = linked.verified().program().clone();
		let row = zero
			.blocks
			.iter_mut()
			.find(|b| b.region == zero.entry)
			.or_fail()?;
		let call = row
			.instructions
			.iter_mut()
			.find(|i| matches!(i.kind, K::Call { .. }))
			.or_fail()?;
		let K::Call { modifiers, .. } = &mut call.kind else {
			return fail!("expected call");
		};
		modifiers.repeat =
			crate::ssa::Repetition::Fixed(crate::ssa::RepeatCount::ONE.checked_mul(0)?);
		let zero = zero.verify_with_captures(
			linked.verified().captures().clone(),
			CompileLimits::default(),
		)?;
		let empty = direct::prepared::prepare_dispatch(zero.runnable().or_fail()?, limits)?;
		verify_eq!(empty.gates().count(), 0)?;
		verify_eq!(empty.matrices().count(), 0)?;
		for basis in 0..16 {
			let mut backend =
				Dense::<false>::from_banks(4, &oracles, &payloads, &[(basis, C::ONE)], 0);
			direct::run(
				runnable,
				&mut backend,
				&RunInputs::default(),
				InterpreterLimits::default(),
			)?;
			let column = Mat::from_fn(16, 1, |i, _| {
				if adjoint {
					expected[(basis, i)].conj()
				} else {
					expected[(i, basis)]
				}
			});
			backend.check(&column)?;
			let mut prepared =
				Dense::<false>::from_banks(4, &oracles, &payloads, &[(basis, C::ONE)], 0);
			direct::run_prepared(
				runnable,
				&dispatch,
				&mut prepared,
				&RunInputs::default(),
				limits,
			)?;
			prepared.check(&column)?;
		}
	}
	Ok(())
}
