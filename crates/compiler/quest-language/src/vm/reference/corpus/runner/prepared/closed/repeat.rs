//! A procedure's repeat count does not multiply its binding checks.
//! A store through a forwarded argument can change the next binding.
use super::*;
use crate::{
	Angle,
	ssa::{InstructionKind, RepeatCount, Repetition},
	vm::{RunOutput, RuntimeCause},
};
use direct::prepared::AdmissionEvent;
use std::ops::ControlFlow::Continue;

fn repeated(program: &VerifiedRoutineProgram, count: usize) -> Result<VerifiedRoutineProgram> {
	let mut table = program.program().clone();
	let entry = table.entry;
	let modifiers = table
		.blocks
		.iter_mut()
		.filter(|block| block.region == entry)
		.flat_map(|block| &mut block.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Call { modifiers, .. } => Some(modifiers),
			_ => None,
		})
		.or_fail()?;
	modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(count)?);
	Ok(table.verify_with_captures(program.captures().clone(), CompileLimits::default())?)
}

// Give the pulse a checked affine angle. Its temporary exact arithmetic
// makes repeated binding work observable even when peak storage is flat.
fn exact_pulse(text: &str) -> Result<VerifiedRoutineProgram> {
	use crate::{
		Routine, Unitary,
		quantum::{Gate, QuantumRegionBuilder},
		routine::link::{Import, link},
	};
	let limits = CompileLimits::default();
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let angle = Angle::parameter(body.parameter("theta")?)?
		.scaled_ratio(2.into(), 3.into())?
		.added(&Angle::pi(1, 7)?)?;
	body.gate(Gate::Rz(angle), &[body.qubit(0)?], &[])?;
	let routine = Routine::<Unitary>::from_region(&body.finish()?, limits)?;
	let base = source(text)?;
	let mut table = base.program().clone();
	let pulse = table
		.routines
		.iter()
		.find(|r| r.name == "pulse")
		.or_fail()?
		.id;
	let imported = table.routine_id(table.routines.len());
	let callee = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Call { region, .. } if *region == pulse => Some(region),
			_ => None,
		})
		.or_fail()?;
	*callee = imported;
	let linked = link(
		&table,
		base.captures(),
		&[Import::new(imported, &routine).angles_first()],
		limits,
	)?;
	Ok(linked.verified().clone())
}

fn run(program: &VerifiedRoutineProgram, limits: InterpreterLimits) -> Result<RunOutput> {
	Ok(direct::run(
		program.runnable().or_fail()?,
		&mut Trace::default(),
		&RunInputs::default(),
		limits,
	)?)
}

fn check_invariant(program: &VerifiedRoutineProgram) -> Result<()> {
	let measure = |count| -> Result<_> {
		let checked = repeated(program, count)?;
		let limits = InterpreterLimits::default();
		let expected = run(&checked, limits)?;
		let dispatch = prepare_dispatch(checked.runnable().or_fail()?, limits)?;
		let exact = InterpreterLimits {
			steps: expected.steps,
			..limits
		};
		let mut result = None;
		let mut repeats = None;
		let mut angles = 0usize;
		let heap = allocation_counter::measure(|| {
			result = Some(
				dispatch.close_observed(exact, usize::MAX, Trace::MATRIX, |event| {
					match event {
						AdmissionEvent::Procedure(n) if repeats.is_none() => repeats = Some(n),
						AdmissionEvent::GateAngle(_) => angles = angles.saturating_add(1),
						_ => {}
					}
					Continue(())
				}),
			);
		});
		verify_eq!(repeats, Some(count))?;
		verify_eq!(angles, 1)?;
		let mut closed = result.or_fail()??;
		verify_eq!(closed.output(), &expected)?;
		let mut trace = Trace::default();
		closed.replay(&mut trace)?;
		verify_eq!(trace.gates.len(), count)?;
		let short = InterpreterLimits {
			steps: exact.steps.checked_sub(1).or_fail()?,
			..limits
		};
		let failure = dispatch
			.close(short, usize::MAX, Trace::MATRIX, |_| {})
			.err()
			.or_fail()?;
		verify_true!(matches!(failure.cause, RuntimeCause::StepLimit))?;
		let retained = closed.retained_bytes();
		let peak = closed.peak_bytes();
		eprintln!("count {count}, {retained} retained, {peak} peak, {heap:?}");
		Ok((
			retained,
			peak,
			heap.count_total,
			heap.bytes_total,
			heap.bytes_max,
		))
	};
	verify_eq!(measure(1)?, measure(32)?)
}

#[gtest]
fn closed_unused_mutable_argument_shares_a_fixed_repeat() -> Result<()> {
	check_invariant(&exact_pulse(
		"gate pulse(theta) a { rz(1.0/theta) a; }
		def step(qubit a, mutable array[int,2] row) { pulse(0.125) a; }
		array[int,2] data={1,2}; qubit q; step(q,data);",
	)?)?;
	// Run the bounded allocation probe first so that loss of sharing
	// fails immediately, before testing the extreme step ceiling.
	let initial = source(
		"gate pulse a { x a; }
		def step(qubit a, mutable array[int,2] row) { pulse a; }
		array[int,2] data={1,2}; qubit q; step(q,data);",
	)?;
	let limits = InterpreterLimits::default();
	let one = run(&initial, limits)?.steps;
	let two = run(&repeated(&initial, 2)?, limits)?.steps;
	let period = two.checked_sub(one).or_fail()?;
	// Project the limit into the same position in an early invocation.
	// The direct run will need at most three bodies to reach this point.
	let residual = usize::MAX
		.checked_sub(one)
		.and_then(|n| n.checked_rem(period))
		.or_fail()?;
	let early = InterpreterLimits {
		steps: one.checked_add(residual).or_fail()?,
		..limits
	};
	let program = repeated(&initial, usize::MAX)?;
	let entry = program.runnable().or_fail()?;
	let expected = direct::run(entry, &mut Trace::default(), &RunInputs::default(), early)
		.err()
		.or_fail()?;
	let dispatch = prepare_dispatch(entry, limits)?;
	let huge = InterpreterLimits {
		steps: usize::MAX,
		..limits
	};
	let actual = dispatch
		.close(huge, usize::MAX, Trace::MATRIX, |_| {})
		.err()
		.or_fail()?;
	verify_true!(matches!(expected.cause, RuntimeCause::StepLimit))?;
	verify_true!(matches!(actual.cause, RuntimeCause::StepLimit))?;
	verify_eq!(
		(
			actual.block,
			actual.instruction,
			actual.span,
			actual.context
		),
		(
			expected.block,
			expected.instruction,
			expected.span,
			expected.context
		)
	)
}

#[gtest]
fn closed_forwarded_reads_and_local_writes_keep_the_outer_binding() -> Result<()> {
	check_invariant(&exact_pulse(
		"gate pulse(theta) a { rz(1.0/theta) a; }
		def leaf(qubit a, mutable array[int,2] row, mutable array[int,2] scratch) -> int {
			scratch[0] += row[1];
			pulse(row[0]) a;
			return scratch[0];
		}
		def step(qubit a, mutable array[int,2] row) -> int {
			array[int,2] local={3,4};
			return leaf(a,row,local);
		}
		array[int,2,2] data={{9,8},{1,2}}; qubit q;
		output int last=step(q,data[1]);",
	)?)
}

#[gtest]
fn closed_forwarded_writes_change_angle_bits_and_the_last_return() -> Result<()> {
	use crate::vm::ClassicalValue;
	for initial in [0.0_f64, -0.0, 0.125, -0.125] {
		let program = source(&format!(
			"gate pulse(theta) a {{ rz(theta) a; }}
			def toggle(qubit a, mutable array[float[64],2] row) -> float[64] {{
				pulse(row[0]) a;
				row[0] = -row[0];
				return row[0];
			}}
			def step(qubit a, mutable array[float[64],2,2] grid) -> float[64] {{
				return toggle(a,grid[1]);
			}}
			array[float[64],2,2] data={{{{0.375,0.5}},{{{initial:?},0.25}}}};
			qubit q; output float[64] last=step(q,data);"
		))?;
		let bits = |index: usize| {
			if index.is_multiple_of(2) {
				initial.to_bits()
			} else {
				(-initial).to_bits()
			}
		};
		for count in [3, 4] {
			let checked = repeated(&program, count)?;
			let limits = InterpreterLimits::default();
			let expected = run(&checked, limits)?;
			let dispatch = prepare_dispatch(checked.runnable().or_fail()?, limits)?;
			let exact = InterpreterLimits {
				steps: expected.steps,
				..limits
			};
			let mut observed = vec![];
			let mut closed =
				dispatch.close_observed(exact, usize::MAX, Trace::MATRIX, |event| {
					if let AdmissionEvent::GateAngle(value) = event {
						observed.push(value.to_bits());
					}
					Continue(())
				})?;
			verify_eq!(observed, (0..count).map(bits).collect::<Vec<_>>())?;
			verify_eq!(closed.output(), &expected)?;
			let Some(ClassicalValue::Scalar(last)) = closed.output().outputs.get("last") else {
				return fail!("missing final result");
			};
			verify_eq!(last.to_f64()?.to_bits(), bits(count))?;
			let mut trace = Trace::default();
			closed.replay(&mut trace)?;
			verify_eq!(trace.gates.len(), count)?;
			for (index, request) in trace.gates.iter().enumerate() {
				verify_eq!(request.parameters, [bits(index)])?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn closed_forwarded_write_exposes_the_next_binding_failure() -> Result<()> {
	use crate::classical::ValueError;
	let program = repeated(
		&source(
			"gate pulse(theta) a { rz(1.0/theta) a; }
		def update(qubit a, mutable array[float[64],2] row) {
			pulse(row[0]) a;
			row[0] -= 1.0;
		}
		def step(qubit a, mutable array[float[64],2,2] grid) { update(a,grid[1]); }
		array[float[64],2,2] data={{0.5,0.25},{1.0,0.0}};
		qubit q; step(q,data);",
		)?,
		3,
	)?;
	let entry = program.runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
	// The first update writes zero into the angle of the second call.
	// Check every earlier interruption, including one step before failure.
	for steps in 0..=128 {
		let limits = InterpreterLimits {
			steps,
			..Default::default()
		};
		let mut trace = Trace::default();
		let expected = direct::run(entry, &mut trace, &RunInputs::default(), limits)
			.err()
			.or_fail()?;
		let mut observations = 0usize;
		let actual = dispatch
			.close(limits, usize::MAX, Trace::MATRIX, |_| {
				observations = observations.saturating_add(1);
			})
			.err()
			.or_fail()?;
		verify_eq!(observations, 0)?;
		verify_eq!(
			(
				actual.block,
				actual.instruction,
				actual.span,
				actual.context
			),
			(
				expected.block,
				expected.instruction,
				expected.span,
				expected.context
			)
		)?;
		match (expected.cause, actual.cause) {
			(RuntimeCause::StepLimit, RuntimeCause::StepLimit) => {}
			(
				RuntimeCause::Value(ValueError::DivisionByZero),
				RuntimeCause::Value(ValueError::DivisionByZero),
			) => {
				return verify_eq!(trace.gates.len(), 1);
			}
			causes => return fail!("unexpected causes at {steps}: {causes:?}"),
		}
	}
	fail!("missing second binding failure")
}
