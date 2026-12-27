//! Compare only observations guaranteed by ADR 0027. Failed registers never
//! reach the amplitude checker. The zero matrix fixture requires a failed projection.
mod calls;
mod controls;
mod direct;
mod prepared;
use super::{C, Vector};
use crate::{
	classical::{ScalarValue, ValueError},
	ssa::{self, BlockId},
	vm::{
		Interpreter, InterpreterLimits, QuantumBackend, RunInputs, RunOutput, RuntimeCause,
		RuntimeError, prepare_dispatch,
	},
};
use googletest::{Result, prelude::*};
use std::{f64::consts::FRAC_1_SQRT_2, io};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Expected {
	Complete,
	ZeroPowerAlias,
	InvalidProjection,
	BufferedBarrier,
	MissingResult,
	Alias,
	Value(ValueError),
	ZeroStep,
	StepLimit,
}

type Execution = std::result::Result<RunOutput, RuntimeError<io::Error>>;

fn outcome(run: &Execution) -> Result<Expected> {
	Ok(match run {
		Ok(_) => Expected::Complete,
		Err(error) => match &error.cause {
			RuntimeCause::Value(value) => Expected::Value(value.clone()),
			RuntimeCause::Alias => Expected::Alias,
			RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate") => {
				Expected::BufferedBarrier
			}
			RuntimeCause::InvalidVerifiedProgram(
				"instruction result count changed after verification",
			) => Expected::MissingResult,
			RuntimeCause::Backend(e) if e.to_string() == "invalid projection" => {
				Expected::InvalidProjection
			}
			RuntimeCause::StepLimit => Expected::StepLimit,
			RuntimeCause::Assertion(message) if message == "range step cannot be zero" => {
				Expected::ZeroStep
			}
			_ => {
				return Err(
					io::Error::other(format!("unexpected execution error {error:?}")).into(),
				);
			}
		},
	})
}

// RunOutput checks keys, types and shapes, but f64 equality collapses signed zero.
fn float_bits(
	expected: &crate::vm::ClassicalValue,
	actual: &crate::vm::ClassicalValue,
) -> Result<()> {
	use crate::vm::ClassicalValue::{Array, Scalar};
	match (expected, actual) {
		(Scalar(a), Scalar(b)) if matches!(a.ty(), crate::classical::ScalarType::Float(_)) => {
			verify_eq!(a.to_f64()?.to_bits(), b.to_f64()?.to_bits())?;
		}
		(Array(a), Array(b)) => {
			for (left, right) in a.iter().zip(b) {
				float_bits(left, right)?;
			}
		}
		_ => {}
	}
	Ok(())
}

pub(super) trait Observations: QuantumBackend<Error = io::Error> + Clone {
	fn check_progress(&self, reference: &Self) -> Result<()>;
	fn check_state(&self, reference: &Self) -> Result<()>;
}

impl Observations for Vector {
	fn check_progress(&self, reference: &Self) -> Result<()> {
		verify_eq!(self.effects, reference.effects)?;
		// The next draw is a pure function of this stream position and seed.
		verify_eq!(self.stream, reference.stream)
	}
	fn check_state(&self, reference: &Self) -> Result<()> {
		self.check(&reference.state)
	}
}

fn compare<B: Observations>(
	(reference, a): (&Execution, &B),
	(other, b): (&Execution, &B),
) -> Result<()> {
	verify_eq!(outcome(reference)?, outcome(other)?)?;
	b.check_progress(a)?;
	match (reference, other) {
		(Ok(expected), Ok(output)) => {
			verify_eq!(expected, output)?;
			for (left, right) in expected.outputs.values().zip(output.outputs.values()) {
				float_bits(left, right)?;
			}
			b.check_state(a)
		}
		(Err(expected), Err(error)) => {
			verify_eq!(
				expected.block.map(BlockId::index),
				error.block.map(BlockId::index)
			)?;
			verify_eq!(expected.instruction.is_some(), error.instruction.is_some())?;
			verify_eq!(expected.span, error.span)?;
			verify_eq!(
				expected.completed_measurements,
				error.completed_measurements
			)?;
			verify_eq!(expected.completed_resets, error.completed_resets)?;
			let context = |err: &RuntimeError<io::Error>| {
				err.context
					.iter()
					.map(|frame| (frame.region.index(), frame.block.index()))
					.collect::<Vec<_>>()
			};
			verify_eq!(context(expected), context(error))
		}
		_ => fail!("different execution outcomes"),
	}
}

// The approved builtin pow(0) collision succeeds before promotion. Only
// this exact input row requires the two linear paths to fail instead.
fn zero_power_alias(program: &crate::vm::reference::Comparison, run: &Execution) -> Result<()> {
	verify_eq!(outcome(run)?, Expected::Alias)?;
	let error = run.as_ref().err().or_fail()?;
	let original = program.checked.blocks().first().or_fail()?;
	let gate = original
		.instructions
		.iter()
		.find(|item| matches!(item.kind, crate::ssa::InstructionKind::Gate { .. }))
		.or_fail()?;
	verify_eq!(error.span.as_deref(), Some(&gate.span.or_fail()?))?;
	verify_eq!(error.block, Some(original.id))?;
	verify_true!(error.instruction.is_some())?;
	verify_eq!(error.completed_measurements, 0)?;
	verify_eq!(error.completed_resets, 0)?;
	verify_eq!(error.context.len(), 1)?;
	let frame = error.context.first().or_fail()?;
	verify_eq!((frame.region, frame.block), (original.region, original.id))
}

pub(super) struct Trial<B> {
	initial: B,
	pub reference: Execution,
	pub old: B,
}

fn check_location(program: &ssa::VerifiedProgram, run: &Execution) -> Result<()> {
	use ssa::InstructionKind::{CheckedTake, Put, PutHeld, Take};
	if let Err(error) = run
		&& let Some(index) = error.instruction
	{
		let id = error.block.or_fail()?;
		let block = program.blocks().get(id.index()).or_fail()?;
		verify_eq!(block.id, id)?;
		let item = block.instructions.get(index).or_fail()?;
		verify_false!(matches!(
			item.kind,
			CheckedTake { .. } | Take { .. } | Put | PutHeld
		))?;
		verify_eq!(item.span.as_ref(), error.span.as_deref())?;
	}
	Ok(())
}

// Return the number of distinct walks which changed relative gate order.
pub(super) fn exercise(
	program: &crate::vm::reference::Comparison,
	inputs: &RunInputs,
	expected: &Expected,
) -> Result<usize> {
	Ok(source_trials(program, inputs, expected)?.0)
}

pub(super) fn exercise_source(
	program: &crate::vm::reference::Comparison,
	runnable: crate::vm::direct::Runnable<'_>,
	inputs: &RunInputs,
	expected: &Expected,
) -> Result<()> {
	let (_, trials) = source_trials(program, inputs, expected)?;
	exercise_linked(program, runnable, inputs, expected, &trials)
}

pub(super) fn exercise_linked<B: Observations>(
	program: &crate::vm::reference::Comparison,
	runnable: crate::vm::direct::Runnable<'_>,
	inputs: &RunInputs,
	expected: &Expected,
	trials: &[Trial<B>],
) -> Result<()> {
	let limits = source_limits(program, expected);
	let dispatch =
		crate::vm::direct::prepared::prepare_dispatch(runnable, InterpreterLimits::default())?;
	for trial in trials {
		for prepared in [false, true] {
			let mut backend = trial.initial.clone();
			let run = if prepared {
				crate::vm::direct::run_prepared(runnable, &dispatch, &mut backend, inputs, limits)
			} else {
				crate::vm::direct::run(runnable, &mut backend, inputs, limits)
			};
			if *expected == Expected::ZeroPowerAlias {
				verify_eq!(outcome(&run)?, Expected::Alias)?;
				backend.check_progress(&trial.old)?;
				let error = run.err().or_fail()?;
				verify_true!(error.instruction.is_some() && error.span.is_some())?;
			} else {
				compare((&trial.reference, &trial.old), (&run, &backend))?;
			}
		}
	}
	Ok(())
}

fn source_trials(
	program: &crate::vm::reference::Comparison,
	inputs: &RunInputs,
	expected: &Expected,
) -> Result<(usize, Vec<Trial<Vector>>)> {
	let width: usize = program
		.draft
		.slots
		.iter()
		.filter_map(|s| match s.ty {
			crate::ssa::Type::Qubit(count) if !s.reference => Some(count),
			_ => None,
		})
		.sum();
	exercise_with(program, inputs, expected, &[], width, starts(width)?)
}

pub(super) fn starts(width: usize) -> Result<Vec<Vector>> {
	verify_that!(width, le(64))?;
	let columns = if width <= 3 { 1_u64 << width } else { 1 };
	let mut starts = (0..columns)
		.map(|basis| Vector::new(width, basis, 0))
		.collect::<Vec<_>>();
	if width != 0 {
		let mut plus = Vector::new(width, 0, 3);
		let ones = u64::MAX >> 64usize.saturating_sub(width);
		plus.state = [
			(0, C::from(FRAC_1_SQRT_2)),
			(ones, C::new(0., FRAC_1_SQRT_2)),
		]
		.into();
		starts.push(plus);
	}

	Ok(starts)
}

fn source_limits(
	program: &crate::vm::reference::Comparison,
	expected: &Expected,
) -> InterpreterLimits {
	let mut limits = InterpreterLimits::default();
	// Acyclic calls need at most one frame per region. The reference
	// interpreter charges the entire register for every allowed frame.
	limits.call_frames = limits
		.call_frames
		.min(program.checked.program().regions.len());
	if *expected == Expected::StepLimit {
		limits.steps = 128;
	}
	limits
}

pub(super) fn exercise_with<B: Observations>(
	program: &crate::vm::reference::Comparison,
	inputs: &RunInputs,
	expected: &Expected,
	captures: &[ScalarValue],
	width: usize,
	starts: Vec<B>,
) -> Result<(usize, Vec<Trial<B>>)> {
	let linear = &program.checked;
	let summary = super::super::admission::reachable::<io::Error>(&program.draft)
		.map_err(|fault| (*fault).finish())?;
	verify_eq!(
		linear.requirements().payload(),
		!summary.payloads.is_empty()
	)?;
	verify_eq!(linear.requirements().oracle(), !summary.oracles.is_empty())?;
	verify_eq!(linear.reachable_oracles(), &summary.oracles)?;
	verify_eq!(linear.reachable_payloads(), &summary.payloads)?;
	verify_eq!(linear.reachable_reset(), summary.reset)?;
	let limits = source_limits(program, expected);
	let mut trials = Vec::new();
	let alias = *expected == Expected::ZeroPowerAlias;
	let baseline = if alias { &Expected::Complete } else { expected };
	for initial in starts {
		let mut old = initial.clone();
		let reference = super::super::run(&program.draft, &mut old, inputs, captures, limits);
		verify_eq!(&outcome(&reference)?, baseline)?;
		if let Ok(output) = &reference {
			verify_eq!(output.allocated_qubits, width)?;
		}
		trials.push(Trial {
			initial,
			reference,
			old,
		});
	}

	let vm = Interpreter::new(limits);
	let replay = |candidate: &ssa::VerifiedProgram| -> Result<()> {
		let prepared = prepare_dispatch(candidate, captures, InterpreterLimits::default())?;
		for (i, trial) in trials.iter().enumerate() {
			for prepared_run in [false, true] {
				let mut backend = trial.initial.clone();
				let run = if prepared_run {
					vm.run_prepared(candidate, &prepared, &mut backend, inputs, captures)
				} else {
					vm.run(candidate, &mut backend, inputs, captures)
				};
				check_location(candidate, &run)?;
				if alias {
					zero_power_alias(program, &run)?;
					backend.check_progress(&trial.old)?;
				} else {
					compare((&trial.reference, &trial.old), (&run, &backend))
						.with_failure_message(|| format!("start {i}, prepared {prepared_run}"))?;
				}
			}
		}
		Ok(())
	};
	replay(linear)?;
	let walks = super::orders::walks(linear)?;
	for walk in &walks {
		replay(&walk.verify(linear)?).with_failure_message(|| format!("{walk:?}"))?;
	}
	let gate_orders = walks.iter().filter(|walk| walk.gate_change).count();
	println!(
		"corpus {expected:?} starts={} orders={} gate_orders={gate_orders}",
		trials.len(),
		walks.len()
	);
	Ok((gate_orders, trials))
}

#[gtest]
fn independent_gates_move_around_calls_and_array_overwrites() -> Result<()> {
	let body = "def flip(qubit a) { x a; }
		 qubit[4] q; array[int,2] a = {3,4};
		 h q[0]; x q[1]; y q[2]; s q[3];
		 array[int,2] saved = a; a[0] = 9; flip(q[1]);
		 output array[int,2] before = saved; output array[int,2] after = a;";
	for (tail, expected) in [
		("", Expected::Complete),
		(
			"measure q[2]; reset q[0]; output int bad = 1 / 0;",
			Expected::Value(ValueError::DivisionByZero),
		),
	] {
		let program = crate::vm::reference::comparison(
			super::import("independent gates", &format!("{body} {tail}"))?.into_typed(),
		)?;
		let gate_orders = exercise(&program, &RunInputs::default(), &expected)?;
		verify_gt!(gate_orders, 0)?;
	}
	Ok(())
}

#[gtest]
fn comparison_detects_signed_zero_in_an_otherwise_identical_output() -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue},
		vm::ClassicalValue,
	};
	let program = crate::vm::reference::comparison(
		super::import("signed zero", "input float x; output float answer = x;")?.into_typed(),
	)?;
	let run = |x| -> Result<_> {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"x",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, x)?),
		)?;
		let mut backend = Vector::new(0, 0, 0);
		let result = super::super::run(
			&program.draft,
			&mut backend,
			&inputs,
			&[],
			InterpreterLimits::default(),
		);
		Ok((result, backend))
	};
	let (positive, first) = run(0.0)?;
	let (negative, second) = run(-0.0)?;
	verify_true!(positive.is_ok() && negative.is_ok())?;
	verify_true!(compare((&positive, &first), (&negative, &second)).is_err())
}
