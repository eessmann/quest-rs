#![cfg(feature = "macros")]
use googletest::prelude::*;
use proptest::{
	prelude::*,
	test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
};
use quest_compile::language::semantic::CompileLimits;
use quest_compile::{
	__macro_support::invoke, Angle, Gate, MatrixPolicy, Numerical, NumericalOperator,
	QuantumRegionBuilder, Routine, Unitary,
};

#[gtest]
fn a_unitary_accepts_adjoint_inverse_and_signed_powers() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let handle = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let invocation = invoke! {
		routine step[1] = ${handle};
		qubit routine;
		input int n;
		adjoint @ step routine;
		pow(n) @ inv @ step routine;
	}?;
	let owner = invocation.verified();
	verify_eq!(owner.call_frames(owner.program().entry), Some(2))
}

#[gtest]
fn mixed_captures_keep_rust_order_hygiene_and_scalar_identity() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let id = builder.parameter("theta")?;
	builder.global_phase(Angle::parameter(id)?, &[])?;
	let pulse = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 48,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let cases = (
		prop_oneof![Just(-0.0_f64), -10.0_f64..10.0],
		-9i16..=9,
		1i16..=8,
	);
	let result = runner.run(&cases, |(value, n, d)| {
		let mut visits = Vec::new();
		let __arguments = value;
		let __captures = pulse.clone();
		let __exact = Angle::pi(n.into(), d.into())?;
		let __value = __exact.clone();
		let invocation = invoke! {
			if (false) { float dead = ${{ visits.push(1); __arguments }}; }
			routine turn(theta)[1] = ${{ visits.push(2); __captures }};
			qubit q;
			turn(${{ visits.push(3); __value }}) q;
			routine again(theta)[1] = ${{ visits.push(4); pulse.clone() }};
			again(${{ visits.push(5); __exact.clone() }}) q;
		}?;
		prop_assert_eq!(visits, [1, 2, 3, 4, 5]);
		let captures = invocation.verified().captures();
		prop_assert_eq!(captures.scalars.len(), 3);
		prop_assert_eq!(
			captures
				.scalars
				.first()
				.ok_or_else(|| TestCaseError::fail("missing float"))?
				.to_f64()?
				.to_bits(),
			value.to_bits()
		);
		prop_assert_eq!(captures.exact.len(), 2);
		prop_assert_eq!(captures.exact.get(&1), Some(&__exact));
		prop_assert_eq!(captures.exact.get(&2), Some(&__exact));
		Ok(())
	});
	expect_true!(result.is_ok(), "{result:?}");
	Ok(())
}

#[gtest]
fn a_failed_binding_between_distinct_successes_keeps_the_original_sources_and_values() -> Result<()>
{
	let policy = MatrixPolicy::default();
	let matrix = |flip: bool| {
		NumericalOperator::from_fn(2, policy, |i, j| f64::from((i != j) == flip).into())
	};
	let make = |operator, width, has_angle| -> Result<Routine<Numerical>> {
		let mut builder = QuantumRegionBuilder::new(width, 0)?;
		if has_angle {
			let theta = builder.parameter("theta")?;
			builder.global_phase(Angle::parameter(theta)?, &[])?;
		}
		builder.numerical(operator, &[builder.qubit(0)?], &[])?;
		Ok(Routine::<Numerical>::from_region(
			&builder.finish()?,
			0.0,
			policy,
			CompileLimits::default(),
		)?)
	};
	let at_one_site = |handle, angle: f64| {
		invoke! {
			routine pulse(theta)[1] = ${handle};
			gate wrap(t) q { pow(2) @ pulse(t) q; }
			input uint n;
			qubit[2] q;
			pow(n) @ adjoint @ negctrl @ wrap(${angle}) q[0],q[1];
		}
	};
	let x = matrix(true)?;
	let identity = matrix(false)?;
	let before = at_one_site(make(x.clone(), 1, true)?, -0.0)?;
	for (width, has_angle) in [(2, true), (1, false)] {
		let invalid = make(identity.clone(), width, has_angle)?;
		let error = at_one_site(invalid, 1.0).err().or_fail()?;
		let diagnostic = error.diagnostic().or_fail()?;
		verify_true!(
			diagnostic
				.notes
				.iter()
				.any(|note| note.contains("macro_invocation.rs:"))
		)?;
	}
	let after = at_one_site(make(identity.clone(), 1, true)?, 0.25)?;
	verify_ne!(before.verified().snapshot(), after.verified().snapshot())?;
	for (bound, expected, angle) in [(before, x, -0.0_f64), (after, identity, 0.25)] {
		let checked = bound.verified();
		verify_true!(checked.requirements().matrix())?;
		let (_, retained, _) = checked.reachable_matrices().next().or_fail()?;
		verify_eq!(retained.storage(), expected.storage())?;
		let value = checked.captures().scalars.first().or_fail()?.to_f64()?;
		verify_eq!(value.to_bits(), angle.to_bits())?;
	}
	Ok(())
}

#[gtest]
fn routine_as_a_gate_name_remains_a_call_inside_a_procedure() -> Result<()> {
	let invocation = invoke! {
		gate routine a { x a; }
		def apply(qubit a) { routine a; }
		qubit q;
		apply(q);
	}?;
	let owner = invocation.verified();
	verify_eq!(owner.call_frames(owner.program().entry), Some(3))
}
