use super::{super::Prepared, Standalone};
use crate::{
	Environment, InterpreterLimits, QubitCount, Register, StateVector,
	routine_calls::{TOLERANCE, caller, examples, expected_output, expected_profiles, routines},
};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::Invocation, language::vm::direct::prepared::prepare_dispatch,
};

fn prepare<'env>(
	env: &'env Environment,
	state: &Register<'_, StateVector>,
	source: Invocation,
) -> Result<Prepared<'env>> {
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let admitted = env.resources.close_coherent(
		source,
		&dispatch,
		&env.resources.preparation_inputs()?,
		Standalone(state.deployment().compiler_snapshot()?),
		None,
		|_| Ok(()),
	)?;
	Ok(admitted.materialize()?)
}

#[gtest]
fn signed_controls_expose_a_missing_child_phase_on_quest() -> Result<()> {
	let env = Environment::builder().build()?;
	let mut state = env.state_vector(QubitCount::new(3)?)?;
	let mut case = routines::controlled_phase();
	let expected = routines::apply(&routines::columns(&case.routines), &case.input);
	case.routines[0].phase_quarters = 0;
	let mut owner = prepare(&env, &state, caller(&case.routines, 0)?)?;
	state.init_pure(&case.input)?;
	owner.admit_run(&mut state)?.execute()?;
	let wrong = state.amplitudes(0, 8)?;
	verify_eq!(wrong, case.input)?;
	verify_true!(routines::compare(&[expected], &[wrong], TOLERANCE).is_err())
}

#[gtest]
fn original_callers_preserve_every_column_and_superposition() -> Result<()> {
	compare_callers(|_| Some(0), 524, 34)
}

#[gtest]
fn common_callers_preserve_all_low_spectator_sectors() -> Result<()> {
	compare_callers(
		|width| {
			Some(match width {
				2 => 1,
				4 => 2,
				_ => 0,
			})
		},
		2064,
		67,
	)
}

#[gtest]
fn five_wire_callers_keep_the_seeded_action_at_the_partition_boundary() -> Result<()> {
	compare_callers(|width| (width == 4).then_some(1), 1024, 64)
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Counts and complex distances over at most 2,064 basis columns"
)]
fn compare_callers(
	spectators: impl Fn(usize) -> Option<usize>,
	columns: usize,
	superpositions: usize,
) -> Result<()> {
	let env = Environment::builder().build()?;
	let mut count = 0;
	let mut states = 0;
	let mut worst_column = 0.0_f64;
	let mut worst_state = 0.0_f64;
	for (index, case) in routines::cases().enumerate() {
		let width = case.routines.last().or_fail()?.width;
		let Some(low) = spectators(width) else {
			continue;
		};
		let mut state = env.state_vector(QubitCount::new(width + low)?)?;
		let source = caller(&case.routines, low)?;
		let mut owner = prepare(&env, &state, source)?;
		let progress = expected_output(&case.routines, low)?;
		let (profiles, pairs) = expected_profiles(&case.routines)?;
		let report = owner.preparation_report();
		verify_eq!(owner.prepared_routine_profiles(), profiles)
			.with_failure_message(|| format!("case {index}"))?;
		verify_eq!(
			(report.matrix_pairs, report.matrix_variants),
			(pairs, pairs)
		)
		.with_failure_message(|| format!("case {index}"))?;
		for (sample, example) in examples(&case, low)?.into_iter().enumerate() {
			state.init_pure(&example.input)?;
			let output = owner.admit_run(&mut state)?.execute()?;
			verify_eq!(output, progress)?;
			let actual = state.amplitudes(0, example.input.len())?;
			let is_basis = sample < 1 << progress.allocated_qubits;
			if is_basis {
				count += 1;
				// The fixed examples have exact identity and X sectors.
				if (width == 2 && ((sample >> low) & 1) == 1)
					|| (width == 3 && !matches!(sample, 1 | 3))
				{
					verify_eq!(actual, example.expected)?;
				}
			} else {
				states += 1;
			}
			for (a, b) in example.expected.iter().zip(&actual) {
				let slot = if is_basis {
					&mut worst_column
				} else {
					&mut worst_state
				};
				*slot = slot.max((a - b).norm());
			}
			routines::compare(&[example.expected], &[actual], TOLERANCE).with_failure_message(
				|| format!("case {index}, low spectators {low}, sample {sample}"),
			)?;
		}
	}
	eprintln!(
		"{count} columns (max error {worst_column:e}), {states} superpositions (max error {worst_state:e})"
	);
	verify_eq!((count, states), (columns, superpositions))
}
