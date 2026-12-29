//! Equivalent callers on different ranks may create their libraries in any order.
use super::{
	Argument, C, Captures, CompileLimits, InterpreterLimits, Routine, RunInputs, Unitary, Vector,
	direct, prepare_dispatch, template,
};
use crate::{
	MatrixPolicy,
	routine::{
		finite,
		inspect::{Checked, Digest, bind},
	},
	semantic::{ErrorKind, template::Invocation},
};
use googletest::prelude::*;

fn gate(text: &str) -> Result<Routine<Unitary>> {
	let (source, files) = template(text)?;
	let input = source.invoke(&Captures::default(), &[], &files)?;
	Ok(input.routine(input.verified().program().routines.last().or_fail()?.id)?)
}

fn rotations(reverse: bool) -> Result<[Routine<Unitary>; 2]> {
	let z = || gate("gate first q { rz(0.125) q; }");
	let x = || gate("gate second q { rx(0.25) q; }");
	if reverse {
		let second = x()?;
		Ok([z()?, second])
	} else {
		Ok([z()?, x()?])
	}
}

fn sequence([z, x]: [Routine<Unitary>; 2]) -> Result<Invocation> {
	let (source, files) =
		template("routine a[1] = capture_0; routine b[1] = capture_1; qubit q; a q; b q;")?;
	Ok(source.invoke(
		&Captures::default(),
		&[Argument::routine(0, z), Argument::routine(1, x)],
		&files,
	)?)
}

fn digest<'a>(roots: impl IntoIterator<Item = Checked<'a>>) -> Result<[u8; 32]> {
	let mut hash = Digest::default();
	hash.checked(roots, CompileLimits::default())?;
	Ok(hash.finalize())
}

#[gtest]
fn agreement_follows_declarations_and_calls_across_independent_owners() -> Result<()> {
	let first = rotations(false)?;
	let second = rotations(true)?;
	let limits = CompileLimits::default();
	let compare = |pair: [Routine<Unitary>; 2]| -> Result<_> {
		let [z, x] = &pair;
		let choice = z.select(x, limits)?;
		let parent = finite::tests::sequence(pair.clone())?;
		let input = sequence(pair)?;
		Ok((
			digest([
				Checked::original(&input),
				Checked::program(input.verified()),
			])?,
			digest([Checked::routine(&choice)])?,
			digest([Checked::routine(&parent)])?,
		))
	};
	let normal = compare(first)?;
	let reversed = compare(second)?;
	expect_eq!(normal.0, reversed.0, "checked invocation");
	expect_eq!(normal.1, reversed.1, "detached select");
	expect_eq!(normal.2, reversed.2, "nested finite call");
	Ok(())
}

fn programs(reverse: bool) -> Result<[Invocation; 3]> {
	let pair = rotations(reverse)?;
	let [z, x] = &pair;
	let select = z.select(x, CompileLimits::default())?;
	let finite = finite::tests::sequence(pair.clone())?;
	let invoke = |text: &str, handle| -> Result<_> {
		let (source, files) = template(text)?;
		Ok(source.invoke(
			&Captures::default(),
			&[Argument::routine(0, handle)],
			&files,
		)?)
	};
	Ok([
		sequence(pair)?,
		invoke(
			"routine composed[1] = capture_0; qubit q; composed q;",
			finite,
		)?,
		invoke(
			"routine choice[2] = capture_0; qubit q; qubit s; choice q,s;",
			select,
		)?,
	])
}

// Finite histories retain their original provenance labels in version 8.
// Agreement compares their first-use ordinals, including after a fresh load.
fn reload(original: &Invocation) -> Result<crate::ssa::VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let (bytes, _) = original.save_program(original.verified(), [], limits)?;
	let load = |nodes| {
		Invocation::load_program(
			&bytes,
			[],
			CompileLimits { nodes, ..limits },
			MatrixPolicy::default(),
		)
	};
	let (_, _, remaining) = load(limits.nodes)?;
	let nodes = limits.nodes.checked_sub(remaining.nodes).or_fail()?;
	verify_eq!(
		load(nodes.checked_sub(1).or_fail()?).err().or_fail()?.kind,
		ErrorKind::Resource
	)?;
	let (loaded, owner, left) = load(nodes)?;
	verify_eq!(left.nodes, 0)?;
	verify_eq!(
		digest([
			Checked::original(original),
			Checked::program(original.verified())
		])?,
		digest([Checked::original(&loaded), Checked::program(&owner)])?
	)?;
	Ok(owner)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "unit phases and two bounded rotations"
)]
fn replay_after_rejected_reload_preserves_every_complex_column() -> Result<()> {
	let run = InterpreterLimits::default();
	let inputs = RunInputs::default();
	for ((original, reversed), width) in programs(false)?.iter().zip(programs(true)?).zip([1, 1, 2])
	{
		let first = reload(original)?;
		let second = reload(&reversed)?;
		let entry = first.runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, run)?;
		for basis in 0..(1 << width) {
			let mut state = Vector::new(width, basis, 51);
			let output = direct::run_prepared(entry, &dispatch, &mut state, &inputs, run)?;
			for other in [original.verified(), reversed.verified(), &second] {
				let mut plain = Vector::new(width, basis, 51);
				verify_eq!(
					direct::run(other.runnable().or_fail()?, &mut plain, &inputs, run)?,
					output
				)?;
				verify_eq!(plain.state, state.state)?;
				verify_eq!(plain.stream, 51)?;
			}
			verify_eq!(state.stream, 51)?;
			// Rx(1/4) Rz(1/8), or the two individual matrices selected by bit 1.
			let z = C::cis(if basis & 1 == 0 { -0.0625 } else { 0.0625 });
			if width == 2 && basis < 2 {
				state.check(&[(basis, z)])?;
			} else {
				let input = if width == 1 { z } else { C::ONE };
				state.check(&[
					(basis, input * 0.125_f64.cos()),
					(basis ^ 1, -C::I * input * 0.125_f64.sin()),
				])?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn sparse_imports_keep_bindings_phase_target_and_sharing() -> Result<()> {
	use proptest::{
		prelude::TestCaseError,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};

	fn check(binding: u8, phase: u8) -> Result<()> {
		// The unused definition leaves a gap between the binding blocks of
		// leaf and pulse. Only those two definitions enter the finite caller.
		let pulse = |angle, shift| {
			gate(&format!(
				"gate leaf(t) q {{ rz(t) q; }}
			 gate unused q {{ ry(0.125) q; }}
			 gate pulse q {{ gphase(0.{shift}); leaf(0.{angle}) q; }}"
			))
		};
		let caller = super::QuantumRegionBuilder::new(2, 0)?.finish()?;
		let contribution = |gates: [&Routine<Unitary>; 3], target| -> Result<_> {
			let body = finite::tests::sequence(gates.map(Clone::clone))?;
			let call = bind(&caller, body, &[caller.qubit(target)?], &[], &[], &[])?;
			digest([Checked::bound(&call)])
		};
		let a = pulse(binding, phase)?;
		let b = pulse(binding ^ 1, phase)?;
		let expected = contribution([&a, &b, &a], 0)?;
		let other_b = pulse(binding ^ 1, phase)?;
		let other_a = pulse(binding, phase)?;
		verify_eq!(expected, contribution([&other_a, &other_b, &other_a], 0)?)?;
		verify_ne!(expected, contribution([&b, &a, &b], 0)?)?;
		verify_ne!(
			expected,
			contribution([&a, &pulse(binding ^ 1, phase ^ 1)?, &a], 0)?
		)?;
		verify_ne!(expected, contribution([&a, &b, &a], 1)?)?;
		verify_ne!(expected, contribution([&a, &b, &other_a], 0)?)
	}

	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(0_u8..10, 0_u8..10), |(binding, phase)| {
		check(binding, phase).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}
