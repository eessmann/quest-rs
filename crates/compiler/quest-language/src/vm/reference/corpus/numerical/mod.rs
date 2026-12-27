//! Genuine finite imports and captures, before and after promotion.
mod bank;
pub(super) mod captures;
mod coherent;
pub(super) mod constructed;
mod dense;
mod requests;
#[cfg(feature = "templates")]
mod stored_captures;

use super::{
	C, RunInputs,
	runner::{self, Expected},
};
use crate::{
	classical::{ScalarValue, ValueError, Width},
	semantic::{self, CompileLimits},
	vm::ClassicalValue,
};
use dense::Dense;
use faer::Mat;
use googletest::{Result, prelude::*};
use quest_compile::{
	Angle, Control, ControlState, Gate, MatrixPolicy, NumericalOperator, OracleFragment, Program,
	ProgramBuilder, QuantumRegionBuilder, circuit, language::semantic::builder::Int,
};
use std::f64::consts::FRAC_1_SQRT_2;

type Plan = Program<quest_compile::Executable>;

struct Fixture<'a> {
	plan: &'a Plan,
	source: crate::vm::reference::Comparison,
	linked: Option<crate::ssa::VerifiedRoutineProgram>,
	captures: Vec<ScalarValue>,
}

impl<'a> Fixture<'a> {
	fn new(plan: &'a Plan) -> Result<Self> {
		// Cargo builds the frontend against the non-test language library.
		// Cross that type boundary with original syntax, never with SSA.
		let syntax = serde_json::from_value(serde_json::to_value(plan.syntax())?)?;
		let captures = plan
			.captures()
			.iter()
			.map(|capture| {
				let value = capture.to_f64()?;
				Ok(ScalarValue::floating(
					crate::classical::FloatWidth::F64,
					value,
				)?)
			})
			.collect::<Result<Vec<_>>>()?;
		// Compare actual capture banks here. The routine linker accepts typed
		// imports, exercised in coherent, in place of OracleFragment declarations.
		let has_captures = !captures.is_empty() || !plan.quantum_payloads().is_empty();
		let linked = if has_captures && plan.oracle_captures().is_empty() {
			Some(semantic::linked_with_captures(
				&syntax,
				&bank::from_plan(plan, &captures)?,
				CompileLimits::default(),
			)?)
		} else {
			None
		};
		let source =
			crate::vm::reference::comparison(semantic::admit(syntax, CompileLimits::default())?)?;
		Ok(Self {
			plan,
			source,
			linked,
			captures,
		})
	}

	fn compare<B: runner::Observations>(
		&self,
		starts: Vec<B>,
		inputs: &RunInputs,
		expected: &Expected,
	) -> Result<Vec<runner::Trial<B>>> {
		let (_, trials) = runner::exercise_with(
			&self.source,
			inputs,
			expected,
			&self.captures,
			self.plan.num_qubits(),
			starts,
		)?;
		if let Some(snapshot) = &self.linked {
			runner::exercise_linked(
				&self.source,
				snapshot.runnable().or_fail()?,
				inputs,
				expected,
				&trials,
			)?;
		}
		Ok(trials)
	}

	fn trial<const DENSITY: bool>(
		&self,
		start: &[(usize, C)],
		seed: u64,
		inputs: &RunInputs,
		expected: &Expected,
	) -> Result<runner::Trial<Dense<'a, DENSITY>>> {
		self.compare(
			vec![Dense::<DENSITY>::new(self.plan, start, seed)],
			inputs,
			expected,
		)?
		.pop()
		.or_fail()
	}

	fn check_pure(&self, start: &[(usize, C)], answer: &[(usize, C)]) -> Result<()> {
		self.check_register::<false>(start, answer)?;
		self.check_register::<true>(start, answer)
	}

	fn check_register<const DENSITY: bool>(
		&self,
		start: &[(usize, C)],
		answer: &[(usize, C)],
	) -> Result<()> {
		self.trial::<DENSITY>(start, 0, &RunInputs::default(), &Expected::Complete)?
			.old
			.check(&Dense::<DENSITY>::new(self.plan, answer, 0).state)
	}
}

#[gtest]
fn signed_matrix_preserves_the_other_sectors_and_the_order_of_both_targets() -> Result<()> {
	let mut region = QuantumRegionBuilder::new(4, 0)?;
	let controls = [
		Control::new(region.qubit(1)?, ControlState::One),
		Control::new(region.qubit(3)?, ControlState::Zero),
	];
	let matrix = Mat::from_fn(4, 4, |row, col| match (row, col) {
		(1, 0) => C::I,
		(2, 1) => -C::ONE,
		(3, 2) => -C::I,
		(0, 3) => C::ONE,
		_ => C::ZERO,
	});
	region.numerical(
		NumericalOperator::from_view(&matrix, MatrixPolicy::default())?,
		&[region.qubit(2)?, region.qubit(0)?],
		&controls,
	)?;
	let plan = Program::from_bound_region(region.finish()?.bind(&[])?)?.compile()?;
	let fixture = Fixture::new(&plan)?;
	for column in 0..16 {
		let (row, phase) = match column {
			2 => (6, C::I),
			6 => (3, -C::ONE),
			3 => (7, -C::I),
			7 => (2, C::ONE),
			_ => (column, C::ONE),
		};
		fixture.check_pure(&[(column, C::ONE)], &[(row, phase)])?;
	}
	let h = FRAC_1_SQRT_2;
	fixture.check_pure(
		&[(2, C::from(h)), (10, C::new(0., h))],
		&[(6, C::new(0., h)), (10, C::new(0., h))],
	)
}

#[gtest]
fn damping_one_half_of_a_phased_bell_pair_keeps_the_surviving_coherence() -> Result<()> {
	let mut region = QuantumRegionBuilder::new(2, 0)?;
	let (low, high) = (region.qubit(0)?, region.qubit(1)?);
	region.gate(Gate::H, &[high], &[])?;
	region.gate(Gate::S, &[high], &[])?;
	region.gate(Gate::X, &[low], &[Control::new(high, ControlState::One)])?;
	let bank = [
		Mat::from_fn(2, 2, |i, j| {
			C::from(match (i, j) {
				(0, 0) => 1.,
				(1, 1) => 0.6,
				_ => 0.,
			})
		}),
		Mat::from_fn(2, 2, |i, j| {
			C::from(if (i, j) == (0, 1) { 0.8 } else { 0. })
		}),
	];
	region.channel(
		bank.iter()
			.map(|k| NumericalOperator::from_view(k, MatrixPolicy::default()))
			.collect::<std::result::Result<_, _>>()?,
		&[low],
		1e-12,
	)?;
	let plan = Program::from_bound_region(region.finish()?.bind(&[])?)?.compile()?;
	let fixture = Fixture::new(&plan)?;
	let trial = fixture.trial::<true>(
		&[(0, C::ONE)],
		0,
		&RunInputs::default(),
		&Expected::Complete,
	)?;
	trial.old.check(&Mat::from_fn(4, 4, |i, j| match (i, j) {
		(0, 0) => C::from(0.5),
		(2, 2) => C::from(0.32),
		(3, 3) => C::from(0.18),
		(0, 3) => C::new(0., -0.3),
		(3, 0) => C::new(0., 0.3),
		_ => C::ZERO,
	}))
}

fn freeze(body: QuantumRegionBuilder) -> Result<OracleFragment> {
	Ok(OracleFragment::builder(body.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?)
}

fn phased_flip() -> Result<NumericalOperator> {
	Ok(NumericalOperator::from_view(
		Mat::from_fn(2, 2, |r, c| match (r, c) {
			(0, 1) => C::I,
			(1, 0) => C::ONE,
			_ => C::ZERO,
		}),
		MatrixPolicy::default(),
	)?)
}

#[gtest]
fn adjoint_of_a_captured_body_preserves_outer_and_local_controls() -> Result<()> {
	// F = i H M where M|0> = |1>, M|1> = i|0>.
	let mut leaf = QuantumRegionBuilder::new(1, 0)?;
	let q = leaf.qubit(0)?;
	leaf.numerical(phased_flip()?, &[q], &[])?;
	leaf.gate(Gate::H, &[q], &[])?;
	leaf.global_phase(Angle::pi(1, 2)?, &[])?;
	let mut parent = QuantumRegionBuilder::new(2, 0)?;
	parent.oracle(
		&freeze(leaf)?,
		&[parent.qubit(0)?],
		&[Control::new(parent.qubit(1)?, ControlState::One)],
	)?;
	let body = freeze(parent)?;
	let mut imported = QuantumRegionBuilder::new(3, 0)?;
	imported.oracle(
		&body.adjoint(),
		&[imported.qubit(2)?, imported.qubit(0)?],
		&[Control::new(imported.qubit(1)?, ControlState::Zero)],
	)?;
	let finite = Program::from_region(imported.finish()?, &[])?.compile()?;
	let captured = circuit! {
		oracle lookup[2] = ${body};
		gate wrapper a,b { lookup a,b; }
		qubit[3] q;
		adjoint @ negctrl @ wrapper q[1],q[2],q[0];
	}?
	.compile()?;
	for plan in [&finite, &captured] {
		let fixture = Fixture::new(plan)?;
		let h = FRAC_1_SQRT_2;
		for column in 0..8 {
			let input = [(column, C::ONE)];
			match column {
				1 => fixture.check_pure(&input, &[(1, C::new(0., -h)), (5, C::from(-h))])?,
				5 => fixture.check_pure(&input, &[(1, C::new(0., h)), (5, C::from(-h))])?,
				_ => fixture.check_pure(&input, &input)?,
			}
		}
		fixture.check_pure(
			&[(1, C::from(h)), (3, C::new(0., h))],
			&[
				(1, C::new(0., -0.5)),
				(5, C::from(-0.5)),
				(3, C::new(0., h)),
			],
		)?;
	}
	Ok(())
}

fn target_input(target: i128) -> Result<RunInputs> {
	let mut inputs = RunInputs::default();
	inputs.insert(
		"target",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, target)?),
	)?;
	Ok(inputs)
}

#[gtest]
fn remapped_feedback_precedes_a_checked_matrix_even_when_its_target_fails() -> Result<()> {
	let mut region = QuantumRegionBuilder::new(2, 1)?;
	let (a, b, bit) = (region.qubit(0)?, region.qubit(1)?, region.bit(0)?);
	region.gate(Gate::H, &[a], &[])?;
	region.gate(Gate::S, &[a], &[])?;
	region.measure(a, bit)?;
	region.gate_if(bit, true, Gate::X, &[b], &[])?;
	region.reset(a)?;
	region.global_phase(Angle::pi(1, 2)?, &[])?;
	let mut builder = ProgramBuilder::new()?;
	let index = builder.input::<Int<64>>("target")?;
	let q = builder.qubit("q", 2)?;
	let low = builder.index(&q, &builder.integer::<64>(0)?)?;
	let high = builder.index(&q, &builder.integer::<64>(1)?)?;
	let zero = builder.bitstring::<1>("0")?;
	let answer = builder.output("bit_read", &zero)?;
	builder.region(region.finish()?.bind(&[])?, &[high, low.clone()], &[answer])?;
	let target = builder.index(&q, &builder.read(&index)?)?;
	builder.matrix(phased_flip()?, &[target], &[(low, false)])?;
	let plan = builder.finish()?.compile()?;
	let fixture = Fixture::new(&plan)?;
	for (seed, bit, index, phase) in [(0, "0", 2, C::I), (3, "1", 1, -C::ONE)] {
		let start = [(0, C::ONE)];
		let answer = [(index, phase)];
		let run = |target, expected: &Expected| -> Result<_> {
			let inputs = target_input(target)?;
			let vector = fixture.trial::<false>(&start, seed, &inputs, expected)?;
			let density = fixture.trial::<true>(&start, seed, &inputs, expected)?;
			Ok((vector, density))
		};
		let (vector, density) = run(-1, &Expected::Complete)?;
		for output in [vector.reference, density.reference] {
			let output = output.as_ref().or_fail()?;
			verify_eq!(
				output.outputs.get("bit_read"),
				Some(&ClassicalValue::Scalar(ScalarValue::bitstring(bit)?))
			)?;
			verify_eq!(
				(output.completed_measurements, output.completed_resets),
				(1, 1)
			)?;
		}
		vector
			.old
			.check(&Dense::<false>::new(&plan, &answer, seed).state)?;
		density
			.old
			.check(&Dense::<true>::new(&plan, &answer, seed).state)?;
		for (target, cause) in [
			(-2, Expected::Alias),
			(
				2,
				Expected::Value(ValueError::Index {
					index: 2,
					length: 2,
				}),
			),
		] {
			let (vector, density) = run(target, &cause)?;
			for result in [vector.reference, density.reference] {
				let failure = result.err().or_fail()?;
				verify_eq!(
					(failure.completed_measurements, failure.completed_resets),
					(1, 1)
				)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn malformed_numerical_banks_are_refused_before_execution() -> Result<()> {
	use quest_compile::LanguageError;
	for (capture, operands) in [(9, 1), (0, 2)] {
		let mut b = ProgramBuilder::new()?;
		let a = b.qubit("a", 1)?;
		let other = b.qubit("other", 1)?;
		b.matrix(phased_flip()?, std::slice::from_ref(&a), &[])?;
		let wires = if operands == 1 {
			vec![a]
		} else {
			vec![a, other]
		};
		b.payload(capture, &wires)?;
		if operands == 2 {
			let Err(LanguageError::Semantic(error)) = b.finish() else {
				return fail!("conflicting payload widths must fail during SSA verification");
			};
			verify_eq!(
				error.kind,
				quest_compile::language::semantic::ErrorKind::InvalidIr
			)?;
			verify_eq!(error.message.as_str(), "conflicting payload widths")?;
			continue;
		}
		let result = b.finish()?.verify();
		verify_true!(matches!(result, Err(LanguageError::Capture { index }) if index == capture))?;
	}
	let mut b = ProgramBuilder::new()?;
	let q = b.qubit("q", 1)?;
	verify_true!(b.matrix(phased_flip()?, &[], &[]).is_err())?;
	verify_true!(
		b.channel(vec![phased_flip()?], &[], 1e-12, MatrixPolicy::default())
			.is_err()
	)?;
	verify_true!(
		b.channel(
			vec![phased_flip()?, phased_flip()?],
			&[q],
			1e-12,
			MatrixPolicy::default()
		)
		.is_err()
	)
}
