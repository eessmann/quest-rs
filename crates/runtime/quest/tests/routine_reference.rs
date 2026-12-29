#[path = "support/routines/mod.rs"]
mod routines;

use googletest::prelude::*;
use num_complex::Complex64 as C;
use routines::{Action, Operation, Routine, columns, compare};

const ZERO: C = C::new(0.0, 0.0);
const I: C = C::new(0.0, 1.0);
const ONE: C = C::new(1.0, 0.0);
const TOLERANCE: f64 = 1e-13;

#[gtest]
fn composition_keeps_the_global_phase_of_every_basis_column() -> googletest::Result<()> {
	// X followed by S, then multiply the whole routine by i.
	let program = [Routine {
		width: 1,
		phase_quarters: 2,
		body: vec![Operation::on(Action::X, [0]), Operation::on(Action::S, [0])],
	}];
	let expected = [vec![ZERO, C::new(-1.0, 0.0)], vec![I, ZERO]];
	compare(&expected, &columns(&program), TOLERANCE)
}

#[gtest]
fn signed_controls_turn_a_child_phase_into_a_relative_phase() -> googletest::Result<()> {
	let case = routines::controlled_phase();
	// Only |001> and |011> pick up i. |000> and |111> are untouched.
	let half = C::new(0.5, 0.0);
	let imaginary_half = C::new(0.0, 0.5);
	let expected = vec![
		half,
		imaginary_half,
		ZERO,
		imaginary_half,
		ZERO,
		ZERO,
		ZERO,
		half,
	];
	let observed = routines::apply(&columns(&case.routines), &case.input);
	compare(&[expected], &[observed], TOLERANCE)
}

#[gtest]
fn every_column_is_sensitive_to_phase_and_control_errors() {
	let mut case = routines::controlled_phase();
	let expected = columns(&case.routines);
	case.routines[0].phase_quarters = 0;
	expect_true!(compare(&expected, &columns(&case.routines), TOLERANCE).is_err());
	case.routines[0].phase_quarters = 2;
	case.routines[1].body[0].controls[1].1 = true;
	expect_true!(compare(&expected, &columns(&case.routines), TOLERANCE).is_err());

	// A common phase or an error solely on the last column must also fail.
	let mut case = routines::controlled_phase();
	case.routines[1].phase_quarters = -1;
	expect_true!(compare(&expected, &columns(&case.routines), TOLERANCE).is_err());
	let mut last = expected.clone();
	last[7][7] = I;
	expect_true!(compare(&expected, &last, TOLERANCE).is_err());
	last[7][7] = C::new(f64::NAN, 0.0);
	expect_true!(compare(&expected, &last, TOLERANCE).is_err());
}

#[gtest]
fn adjoint_and_powers_include_the_numerical_child_phase() -> googletest::Result<()> {
	// U|0> = i|1>, U|1> = -|0>. Thus U² = -iI and (U†)³ = -U.
	let program = [
		Routine {
			width: 1,
			phase_quarters: 2,
			body: vec![Operation::on(
				Action::Numerical([[ZERO, I], [ONE, ZERO]]),
				[0],
			)],
		},
		Routine {
			width: 1,
			phase_quarters: 0,
			body: vec![
				Operation::on(
					Action::Call {
						routine: 0,
						adjoint: true,
						repeats: 3,
					},
					[0],
				),
				Operation::on(
					Action::Call {
						routine: 0,
						adjoint: false,
						repeats: 0,
					},
					[0],
				),
			],
		},
	];
	let expected = [vec![ZERO, C::new(0.0, -1.0)], vec![ONE, ZERO]];
	compare(&expected, &columns(&program), TOLERANCE)
}

#[gtest]
fn a_remapped_select_conjugates_only_the_zero_choice() -> googletest::Result<()> {
	// The call reverses the two wires. Qubit 0 now selects S† X S
	// (|0> -> -i|1>, |1> -> i|0>) or X on qubit 1.
	let case = routines::selected_conjugation();
	let expected = [
		vec![ZERO, ZERO, C::new(0.0, -1.0), ZERO],
		vec![ZERO, ZERO, ZERO, ONE],
		vec![I, ZERO, ZERO, ZERO],
		vec![ZERO, ONE, ZERO, ZERO],
	];
	compare(&expected, &columns(&case.routines), TOLERANCE)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Complex scalar inner products"
)]
fn reproducible_nested_cases_preserve_all_inner_products() -> googletest::Result<()> {
	let cases: Vec<_> = routines::cases().collect();
	verify_eq!(cases, routines::cases().collect::<Vec<_>>())?;
	for (index, case) in cases.iter().enumerate() {
		let basis = columns(&case.routines);
		verify_eq!(basis.len(), case.input.len())?;
		let dot = |a: &[C], b: &[C]| a.iter().zip(b).map(|(x, y)| x.conj() * y).sum::<C>();
		let output = routines::apply(&basis, &case.input);
		verify_le!((dot(&case.input, &case.input) - ONE).norm(), TOLERANCE)?;
		verify_le!((dot(&output, &output) - ONE).norm(), TOLERANCE)?;
		for (i, a) in basis.iter().enumerate() {
			verify_le!((dot(a, &output) - case.input[i]).norm(), TOLERANCE)
				.with_failure_message(|| format!("case {index}, input amplitude {i}"))?;
			for (j, b) in basis.iter().enumerate() {
				let expected = if i == j { ONE } else { ZERO };
				verify_le!((dot(a, b) - expected).norm(), TOLERANCE)
					.with_failure_message(|| format!("case {index}, basis columns {i} and {j}"))?;
			}
		}
	}
	Ok(())
}
