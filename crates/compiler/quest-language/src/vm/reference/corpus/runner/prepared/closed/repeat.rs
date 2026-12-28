//! A procedure's repeat count does not multiply its binding checks.
//! A store through a forwarded argument can change the next binding.
use super::*;
use crate::{
	Angle,
	ssa::{InstructionKind, RepeatCount, Repetition},
	vm::{RunOutput, RuntimeCause},
};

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
		let heap = allocation_counter::measure(|| {
			result = Some(dispatch.close(exact, usize::MAX, Trace::MATRIX, |_| {}));
		});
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
	)?)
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
