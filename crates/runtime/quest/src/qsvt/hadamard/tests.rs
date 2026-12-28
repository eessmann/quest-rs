#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "at most sixteen amplitudes in a fixed layout"
)]
use super::{NativeDispatchReport, controlled_call};
use crate::{
	Complex64 as C, Environment, QubitCount,
	execution::{ClosedCalls, RoutineWork, committed},
	preparation::{NumericalStamp, Requests},
};
use googletest::prelude::*;
use quest_compile::{Angle, NumericalOperator, OracleFragment, QuantumRegionBuilder};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::{
	NumericalPolicy,
	encoding::{EncodingBuilder, Left, LogicalSpace, Right},
	materialize::materialize_program,
	transform::TransformBuilder,
};

#[gtest]
fn controlled_main_and_complex_matrix_keep_the_reference_branch_and_idle_wire() -> Result<()> {
	let env = Environment::builder().build()?;
	let policy = NumericalPolicy::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(
		NumericalOperator::from_fn(2, policy.matrix_policy(), |i, j| match (i, j) {
			(1, 0) => C::ONE,
			(0, 1) => C::I,
			_ => C::ZERO,
		})?,
		&[builder.qubit(0)?],
		&[],
	)?;
	builder.global_phase(Angle::pi(1, 7)?, &[])?;
	let raw = builder.finish()?.bind(&[])?;
	let encoding = EncodingBuilder::new()
		.oracle(
			OracleFragment::builder(raw.clone())
				.matrix_tolerance(1e-12)?
				.build()?,
		)
		.left(LogicalSpace::<Left>::coordinates(2, &[0], policy)?)
		.right(LogicalSpace::<Right>::coordinates(2, &[0], policy)?)
		.normalization(1.)?
		.build()?;
	let transform = TransformBuilder::new()
		.encoding(encoding)
		.standard(PhaseSequence::<WxSymmetric>::builder(vec![0.21]).build()?)
		.build()?;
	// Degree zero has no oracle use. Expect H, X/Rz/X, Rz, H.
	for (program, count) in [(transform.main(), 6), (&raw, 2)] {
		let reference = materialize_program(program, policy)?;
		let width = program.num_qubits();
		let active = 1usize << width;
		let call = controlled_call(&env.resources, program, 1)?;
		let inputs = env.resources.preparation_inputs()?;
		let mut requests = Requests::new(&inputs, width + 2)?;
		let (mut stage, work) =
			ClosedCalls::request(&mut requests, &[call], 2, RoutineWork::default())?;
		let observed = NativeDispatchReport::new(work.dispatches(), 2, true, false)?;
		verify_eq!(observed.circuit(), count)?;
		verify_eq!(observed.total(), count + 19)?;
		let admitted = requests.admit()?;
		let (_hold, uploads) = admitted.reserve(&env.resources)?;
		let stamp = NumericalStamp::new(&env.resources, width + 2, &admitted, &inputs, None);
		let pools = admitted.materialize()?;
		drop(uploads);
		let mut vector = env.state_vector(QubitCount::new(width + 2)?)?;
		for column in 0..active * 4 {
			vector.init_zero()?;
			for bit in 0..width + 2 {
				if column & (1 << bit) != 0 {
					vector.x(bit)?;
				}
			}
			let effect = committed(&env, &mut vector, &stamp, &mut stage, &pools)?;
			verify_eq!(effect.count_total, 0)?;
			for row in 0..active * 4 {
				let expected = if column & active == 0 {
					C::from(f64::from(row == column))
				} else if row / active == column / active {
					reference[(row % active, column % active)]
				} else {
					C::ZERO
				};
				// At most six two-by-two factors, allowing four ulps per factor.
				verify_that!(
					(vector.amplitude(row)? - expected).norm(),
					le(24. * f64::EPSILON)
				)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn raw_admission_keeps_native_control_evidence_separate_from_the_stage_tolerance() -> Result<()> {
	let env = Environment::builder().build()?;
	let policy = NumericalPolicy::default().matrix_policy();
	let program = |scale: f64, admit| -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let mut matrix =
			NumericalOperator::from_fn(2, policy, |row, column| match (row, column) {
				(0, 1) => C::new(0., scale),
				(1, 0) => C::ONE,
				_ => C::ZERO,
			})?;
		if admit {
			matrix = matrix.admit_unitary(0., policy, 64)?;
		}
		builder.numerical(matrix, &[builder.qubit(0)?], &[])?;
		Ok(builder.finish()?.bind(&[])?)
	};
	// One 2e-11 entry perturbation has a residual near 4e-11.
	// A tenfold larger perturbation exceeds the stage's 1e-10 tolerance.
	verify_true!(controlled_call(&env.resources, &program(1. + 2e-10, false)?, 0).is_err())?;
	for (scale, explicit) in [(1. + 2e-11, false), (1., true)] {
		let call = controlled_call(&env.resources, &program(scale, explicit)?, 0)?;
		let mut requests = Requests::new(&env.resources.preparation_inputs()?, 2)?;
		let result = ClosedCalls::request(&mut requests, &[call], 2, RoutineWork::default());
		if explicit {
			result?;
			requests.admit()?;
		} else {
			verify_true!(matches!(result, Err(crate::Error::Unsupported(_))))?;
		}
	}
	Ok(())
}

#[gtest]
fn thirty_one_wire_controlled_stage_needs_only_the_written_gate() -> Result<()> {
	let env = Environment::builder().build()?;
	let mut builder = QuantumRegionBuilder::new(31, 0)?;
	builder.gate(quest_compile::Gate::X, &[builder.qubit(30)?], &[])?;
	let call = controlled_call(&env.resources, &builder.finish()?.bind(&[])?, 0)?;
	let mut requests = Requests::new(&env.resources.preparation_inputs()?, 32)?;
	let (_, work) = ClosedCalls::request(&mut requests, &[call], 1, RoutineWork::default())?;
	verify_eq!(work.dispatches(), 1)?;
	let report = requests.admit()?.preparation_report();
	verify_eq!(report.static_gates, 1)?;
	verify_eq!(report.matrix_pairs, 0)?;
	eprintln!("31-wire gate under one Hadamard control {report:?}");
	Ok(())
}
