//! Builder admission and publication for retained finite definitions.
use super::{ProgramLimits, Records};
use crate::{
	MatrixPolicy, Numerical, NumericalOperator, Routine,
	quantum::{Error, QuantumRegionBuilder},
	semantic::CompileLimits,
};
use googletest::prelude::*;

fn matrix() -> Result<(Routine<Numerical>, NumericalOperator)> {
	let policy = MatrixPolicy::default();
	let matrix = NumericalOperator::from_fn(2, policy, |i, j| f64::from(i != j).into())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(matrix.clone(), &[builder.qubit(0)?], &[])?;
	let routine = Routine::<Numerical>::from_region(
		&builder.finish()?,
		0.0,
		policy,
		CompileLimits::default(),
	)?;
	Ok((routine, matrix))
}

#[gtest]
fn failed_definition_releases_its_name_budget_and_matrix_charge() -> Result<()> {
	let (a, raw) = matrix()?;
	let (b, _) = matrix()?;
	let limits = ProgramLimits {
		max_matrix_bytes: raw.bytes(),
		compile: CompileLimits::default(),
		..ProgramLimits::default()
	};
	let mut caller = Records::with_limits(1, 0, limits)?;
	let first = caller.define("a", a.clone())?;
	expect_true!(matches!(
		caller.define("b", b),
		Err(Error::Budget("program matrix bytes"))
	));
	let second = caller.define("b", a.adjoint())?;
	let wire = caller.qubit(0)?;
	let before = caller.call(first, &[wire], &[], &[])?;
	let after = caller.call(second, &[wire], &[], &[])?;
	expect_eq!(before.index(), 0);
	expect_eq!(after.index(), 1);
	Ok(())
}

#[gtest]
fn every_binding_gets_the_full_budget_and_shares_it_across_calls() -> Result<()> {
	use crate::{Angle, Unitary, quantum::Gate};
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let parameter = Angle::parameter(b.parameter("formal")?)?;
	b.gate(Gate::Rx(parameter), &[b.qubit(0)?], &[])?;
	let leaf = Routine::<Unitary>::from_region(&b.finish()?, CompileLimits::default())?;
	let limits = ProgramLimits {
		compile: CompileLimits {
			nodes: 35_000,
			..CompileLimits::default()
		},
		..ProgramLimits::default()
	};
	let mut caller = Records::with_limits(1, 0, limits)?;
	let def = caller.define("rx", leaf)?;
	let p = caller.parameter("angle")?;
	let first = caller.call(def, &[caller.qubit(0)?], &[Angle::parameter(p)?], &[])?;
	let second = caller.call(def, &[caller.qubit(0)?], &[Angle::pi(1, 4)?], &[])?;
	let third = caller.call(def, &[caller.qubit(0)?], &[Angle::parameter(p)?], &[])?;
	let bind = |value| -> Result<_> {
		let mut bindings = caller.bindings(&[(p, value)])?;
		let x = caller.invocation(first)?.bind(&mut bindings)?;
		let y = caller.invocation(second)?.bind(&mut bindings)?;
		expect_true!(matches!(
			caller.invocation(third)?.bind(&mut bindings),
			Err(Error::WorkLimit)
		));
		Ok((
			x.arguments().next().or_fail()?.0.to_bits(),
			y.arguments().next().or_fail()?.0.to_bits(),
		))
	};
	for theta in [0.0_f64, -0.0, 0.375] {
		expect_eq!(
			bind(theta)?,
			(theta.to_bits(), std::f64::consts::FRAC_PI_4.to_bits())
		);
		expect_true!(bind(f64::NAN).is_err());
	}
	Ok(())
}

#[gtest]
fn rejected_call_retains_neither_its_span_nor_an_occurrence() -> Result<()> {
	use crate::quantum::SourceSpan;
	let (child, _) = matrix()?;
	let limits = ProgramLimits {
		max_operations: 1,
		compile: CompileLimits {
			storage_bytes: 1 << 20,
			..CompileLimits::default()
		},
		..ProgramLimits::default()
	};
	let mut caller = Records::with_limits(1, 0, limits)?;
	let def = caller.define("x", child.repeat(usize::MAX)?)?;
	let wire = caller.qubit(0)?;
	caller.set_source(Some(SourceSpan::new("x".repeat(1 << 20), 3, 4)?));
	verify_true!(matches!(
		caller.call(def, &[wire], &[], &[]),
		Err(Error::StorageLimit)
	))?;
	caller.set_source(None);
	let site = caller.call(def, &[wire], &[], &[])?;
	verify_eq!(site.index(), 0)?;
	verify_true!(matches!(
		caller.call(def, &[wire], &[], &[]),
		Err(Error::Budget("operation count"))
	))
}

#[gtest]
fn compile_limits_include_inactive_frames_and_invocation_controls() -> Result<()> {
	use crate::quantum::{Control, ControlState::Zero};
	let (child, _) = matrix()?;
	let child = child.repeat(0)?;
	let mut limits = ProgramLimits::default();
	limits.compile.qubits = 1;
	limits.compile.call_depth = 0;
	let mut shallow = Records::with_limits(2, 0, limits)?;
	expect_true!(matches!(
		shallow.define("x", child.clone()),
		Err(Error::Budget("routine depth"))
	));
	limits.compile.call_depth = 1;
	let mut caller = Records::with_limits(2, 0, limits)?;
	let wide = child.controlled(&[Zero], CompileLimits::default())?;
	expect_true!(matches!(
		caller.define("x", wide),
		Err(Error::Budget("routine width"))
	));
	let id = caller.define("x", child)?;
	let wire = caller.qubit(0)?;
	let control = Control::new(caller.qubit(1)?, Zero);
	expect_true!(matches!(
		caller.call(id, &[wire], &[], &[control]),
		Err(Error::Budget("routine width"))
	));
	verify_eq!(caller.call(id, &[wire], &[], &[])?.index(), 0)
}
