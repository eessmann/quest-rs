//! Full columns of a numerical routine from its mathematical definition.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Small fixed complex matrices"
)]
use super::{C, Dense, Mat};
use crate::{
	Angle, MatrixPolicy, Numerical, NumericalOperator, Routine, Unitary,
	quantum::{Control, ControlState, Gate, QuantumRegionBuilder},
	routine::{
		inspect,
		link::{Import, link},
	},
	semantic::CompileLimits,
	ssa::{CallArgument, CallModifiers, InstructionKind as K},
	vm::{
		InterpreterLimits, RunInputs,
		direct::{
			self,
			prepared::{PreparedInvocations, Progress},
		},
	},
};
use googletest::prelude::*;
use std::{collections::BTreeMap, f64::consts::FRAC_1_SQRT_2};

fn start() -> Progress<'static> {
	Progress {
		context: &[],
		instruction: 0,
		span: None,
		steps: 0,
		completed_measurements: 0,
		completed_resets: 0,
	}
}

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
	let region = QuantumRegionBuilder::new(4, 0)?.finish()?;
	let wires = [
		region.qubit(3)?,
		region.qubit(0)?,
		region.qubit(1)?,
		region.qubit(2)?,
	];
	let roots = [
		inspect::bind(&region, choice.clone(), &wires, &[], &[], &[])?,
		inspect::bind(&region, choice.adjoint(), &wires, &[], &[], &[])?,
	];
	let mut finite = PreparedInvocations::new(roots.iter(), usize::MAX)?;
	let mut sites = finite.sites().collect::<Vec<_>>().into_iter();
	let payloads = BTreeMap::new();
	for adjoint in [false, true] {
		let checked = finite.check(
			sites.next().or_fail()?,
			start(),
			InterpreterLimits::default(),
		)?;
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
			let mut backend =
				Dense::<false>::from_banks(4, &oracles, &payloads, &[(basis, C::ONE)], 0);
			finite.run_checked(&checked, &mut backend)?;
			// The dense checker allows 2e-12 for binary64 H products,
			// phases and matrix multiplication, without phase alignment.
			backend.check(&column)?;
		}
	}
	Ok(())
}

#[gtest]
fn finite_publications_with_local_capture_zero_apply_their_own_signed_columns() -> Result<()> {
	use proptest::{
		prelude::any,
		test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner},
	};
	let cases = (any::<[bool; 4]>(), -8_i32..=8, 0_usize..=3);
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 24,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&cases, |(flags, angle, repeat)| {
		compare_columns(flags, f64::from(angle) / 8., repeat)
			.map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	compare_columns([false, true, true, true], -0.0, 1)
}

// The target swaps bits on a selected sector. Each publication's
// distinct imaginary phase is attached to a different input column.
fn compare_columns(
	[first, second, adjoint, swap]: [bool; 4],
	theta: f64,
	repeat: usize,
) -> Result<()> {
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let owner = QuantumRegionBuilder::new(3, 0)?.finish()?;
	let [a, b, c] = [owner.qubit(0)?, owner.qubit(1)?, owner.qubit(2)?];
	let control = |q, s| {
		Control::new(
			q,
			if s {
				ControlState::One
			} else {
				ControlState::Zero
			},
		)
	};
	let [target_wire, control_wire] = if swap { [b, a] } else { [a, b] };
	let build = |side: usize| -> Result<_> {
		let mut b = QuantumRegionBuilder::new(1, 0)?;
		let target = [b.qubit(0)?];
		let parameter = Angle::parameter(b.parameter("rotation")?)?;
		let matrix = NumericalOperator::from_fn(2, policy, |r, c| {
			if r == c {
				C::ZERO
			} else if c == side {
				C::I
			} else {
				C::ONE
			}
		})?;
		// The first written operation receives local capture zero.
		b.numerical(matrix, &target, &[])?;
		b.gate(Gate::Rz(parameter), &target, &[])?;
		let gate =
			Routine::<Numerical>::from_region(&b.finish()?, 0., policy, limits)?.repeat(repeat)?;
		let gate = if adjoint { gate.adjoint() } else { gate };
		Ok(inspect::bind(
			&owner,
			gate,
			&[target_wire],
			&[control(control_wire, first), control(c, second)],
			&[Angle::radians(theta)?],
			&[],
		)?)
	};
	let calls = [build(0)?, build(1)?];
	let mut plan = PreparedInvocations::new(calls.iter(), usize::MAX)?;
	for dispatch in plan.dispatches() {
		let mut matrices = dispatch.matrices();
		verify_eq!(matrices.len(), usize::from(repeat != 0))?;
		if let Some((key, _, signs)) = matrices.next() {
			verify_eq!(key, 0)?;
			verify_eq!(signs, [first, second].as_slice())?;
		}
	}
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	let sites = plan.sites().collect::<Vec<_>>();
	for (side, site) in sites.into_iter().enumerate() {
		let checked = plan.check(site, start(), InterpreterLimits::default())?;
		for basis in 0..8 {
			let mut backend =
				Dense::<false>::from_banks(3, &oracles, &payloads, &[(basis, C::ONE)], 0);
			plan.run_checked(&checked, &mut backend)?;
			let mut row = basis;
			let mut phase = C::ONE;
			if (basis >> control_wire.index()) & 1 == usize::from(first)
				&& (basis >> 2) & 1 == usize::from(second)
			{
				for _ in 0..repeat {
					let input = ((row >> target_wire.index()) & 1) ^ usize::from(adjoint);
					let matrix_phase = if input == side { C::I } else { C::ONE };
					// The rotation acts on the output bit of the flip.
					let factor =
						matrix_phase * C::cis(if input == 0 { theta / 2. } else { -theta / 2. });
					phase *= if adjoint { factor.conj() } else { factor };
					row ^= 1 << target_wire.index();
				}
			}
			// The same 2e-12 dense tolerance covers at most three
			// trigonometric factors and products of unit complex numbers.
			backend.check(&Mat::from_fn(
				8,
				1,
				|r, _| if r == row { phase } else { C::ZERO },
			))?;
		}
	}
	Ok(())
}
