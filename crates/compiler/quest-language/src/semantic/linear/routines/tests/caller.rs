//! Caller admission before the quantum walk. The caller has consumed the
//! call instruction, including its checked take when present.
use super::check;
use crate::{
	semantic::CompileLimits,
	ssa::{InstructionKind, RegionId, VerifiedRoutineProgram},
	vm::{
		InterpreterLimits, RuntimeCause, RuntimeContext, RuntimeError,
		caller::{Bindings, Invocation, Progress},
		repetition::BoundPower,
	},
};
use googletest::prelude::*;
use std::{io, num::NonZeroUsize};

type Failure = RuntimeError<io::Error>;

// Supply the state at the coherent call boundary, without a second
// interpreter for the surrounding control flow.
fn admit(
	checked: &VerifiedRoutineProgram,
	limits: InterpreterLimits,
	steps: usize,
	width: NonZeroUsize,
	angles: &[f64],
) -> Result<std::result::Result<usize, Failure>> {
	let (call, location) = site(checked, width, angles, None)?;
	let progress = Progress {
		context: std::slice::from_ref(&location.context),
		steps,
		instruction: location.instruction,
		span: location.span,
		completed_measurements: 0,
		completed_resets: 0,
	};
	let mut bindings = Bindings::new::<io::Error>(checked, limits)?;
	Ok(bindings
		.admit(call, progress)
		.map(|admitted| admitted.steps()))
}

struct Location {
	context: RuntimeContext,
	instruction: usize,
	span: Option<crate::SourceSpan>,
}

fn site<'a>(
	checked: &VerifiedRoutineProgram,
	width: NonZeroUsize,
	angles: &'a [f64],
	count: Option<crate::classical::ScalarValue>,
) -> Result<(Invocation<'a>, Location)> {
	let program = checked.program();
	let block = program
		.blocks
		.iter()
		.find(|b| b.region == program.entry)
		.or_fail()?;
	let (instruction, routine, modifiers, span) = block
		.instructions
		.iter()
		.enumerate()
		.find_map(|(index, item)| match &item.kind {
			InstructionKind::Call {
				region, modifiers, ..
			} => Some((index, *region, modifiers, item.span)),
			_ => None,
		})
		.or_fail()?;
	let context = RuntimeContext {
		region: RegionId::new(program.id, program.entry.index()),
		block: block.id,
	};
	let power =
		BoundPower::bind::<io::Error>(modifiers, |_| count.ok_or(RuntimeCause::Uninitialized))
			.or_fail()?;
	Ok((
		Invocation {
			routine,
			width,
			power,
			angles,
		},
		Location {
			context,
			instruction,
			span,
		},
	))
}

#[gtest]
fn source_barrier_debits_dispatch_before_the_original_failure() -> Result<()> {
	let text = "gate fenced a { barrier a; } qubit q; fenced q;";
	let program = check(text, CompileLimits::default())?;
	for steps in [7, 8] {
		let limits = InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		};
		let error = admit(&program, limits, 4, NonZeroUsize::MIN, &[])?
			.err()
			.or_fail()?;
		verify_true!(matches!(
			(steps, &error.cause),
			(7, RuntimeCause::StepLimit)
				| (
					8,
					RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
				)
		))?;
		verify_eq!(error.context.len(), 2)?;
		verify_eq!(error.instruction, Some(0))?;
		verify_eq!(
			error.span.or_fail()?.range().start,
			text.find("barrier").or_fail()?
		)?;
	}
	Ok(())
}

#[gtest]
fn the_final_shared_binding_fails_before_the_reversed_call_can_start() -> Result<()> {
	use crate::classical::ValueError;
	let source = include_str!("../../../../vm/reference/corpus/runner/shared.qasm");
	let checked = check(source, CompileLimits::default())?;
	let shallow = InterpreterLimits {
		call_frames: 11,
		..InterpreterLimits::default()
	};
	let failure = admit(&checked, shallow, 6, NonZeroUsize::MIN, &[1023.0])?
		.err()
		.or_fail()?;
	verify_true!(matches!(failure.cause, RuntimeCause::FrameLimit))?;
	verify_eq!(failure.context.len(), 11)?;
	verify_eq!(
		failure.span.or_fail()?.range().start,
		source.find("leaf(t) a;").or_fail()?
	)?;
	// 1,024 leaves cost ten steps each, the 1,023 splitters nine each,
	// and each level adds 2,048 replay steps. The final division precedes
	// three leaf steps, ten terminators and 2+4+...+1,024 replays.
	// Main has spent six steps when entering level10.
	for steps in [37_873, 37_874] {
		let limits = InterpreterLimits {
			call_frames: 12,
			steps,
			..InterpreterLimits::default()
		};
		let error = admit(&checked, limits, 6, NonZeroUsize::MIN, &[1023.0])?
			.err()
			.or_fail()?;
		verify_true!(matches!(
			(steps, &error.cause),
			(37_873, RuntimeCause::StepLimit)
				| (37_874, RuntimeCause::Value(ValueError::DivisionByZero))
		))
		.with_failure_message(|| format!("{error:?}"))?;
		verify_eq!(error.context.len(), 12)?;
		verify_eq!(
			error.span.or_fail()?.range().start,
			source.find("1.0 /").or_fail()?
		)?;
	}
	Ok(())
}

#[gtest]
fn the_complete_broadcast_is_admitted_before_replay_at_every_positive_power() -> Result<()> {
	let source = include_str!("../../../../vm/reference/corpus/runner/repeated_adjoint.qasm");
	let width = NonZeroUsize::new(2).or_fail()?;
	// 7 caller steps, 12 for each lane of the original pulse, then
	// 6 replays per repetition. The caller's terminator follows this.
	for (count, exact) in [(1, 37usize), (3, 49), (1_000_000, 6_000_031)] {
		let checked = check(
			&source.replace("pow(3)", &format!("pow({count})")),
			CompileLimits::default(),
		)?;
		let limits = InterpreterLimits {
			steps: exact,
			storage_bytes: 4096,
			..InterpreterLimits::default()
		};
		verify_eq!(admit(&checked, limits, 7, width, &[])??, exact)?;
		let short = InterpreterLimits {
			steps: exact.checked_sub(1).or_fail()?,
			..limits
		};
		let failure = admit(&checked, short, 7, width, &[])?.err().or_fail()?;
		verify_true!(matches!(failure.cause, RuntimeCause::StepLimit))?;
		verify_eq!(failure.context.len(), 1)?;
		verify_eq!(
			failure.span.or_fail()?.range().start,
			source.find("inv").or_fail()?
		)?;
	}
	Ok(())
}

#[gtest]
fn changing_a_signed_broadcasts_inputs_rechecks_the_chosen_path_even_at_zero() -> Result<()> {
	use crate::classical::{ScalarValue, ValueError, Width};
	let text = include_str!("../../../../vm/reference/corpus/runner/nested_call.qasm");
	let checked = check(text, CompileLimits::default())?;
	let mut bindings = Bindings::new::<io::Error>(&checked, InterpreterLimits::default())?;
	for count in [0, -2, 1] {
		let count = ScalarValue::signed(Width::new(64)?, count)?;
		for (theta, expected, token, depth) in [
			(0.0, ValueError::DivisionByZero, "pi", 3),
			(0.5, ValueError::NonFinite, "sqrt", 2),
		] {
			let angles = [theta];
			let (call, location) = site(
				&checked,
				NonZeroUsize::new(2).or_fail()?,
				&angles,
				Some(count),
			)?;
			let progress = Progress {
				context: std::slice::from_ref(&location.context),
				steps: 18,
				instruction: location.instruction,
				span: location.span,
				completed_measurements: 1,
				completed_resets: 1,
			};
			let error = bindings
				.admit::<io::Error>(call, progress)
				.err()
				.or_fail()?;
			verify_true!(matches!(&error.cause,RuntimeCause::Value(value) if *value==expected))?;
			verify_eq!(
				error.span.or_fail()?.range().start,
				text.find(token).or_fail()?
			)?;
			verify_eq!(error.context.len(), depth)?;
			verify_eq!(
				(error.completed_measurements, error.completed_resets),
				(1, 1)
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn all_operand_bounds_precede_expansion_and_alias_even_at_zero() -> Result<()> {
	use crate::classical::ValueError;
	let source = "gate fenced(index) a { barrier a,a,a[int(index)]; } qubit q; fenced(1.0) q;";
	for (operation, short) in [
		("barrier", false),
		("pow(0) @ ccx", false),
		("pow(32) @ ccx", true),
	] {
		let text = source.replace(
			"a,a,a[int(index)]",
			"a[int(index)+0],a[int(index)-0],a[int(index)]",
		);
		let checked = check(
			&text.replace("barrier", operation),
			CompileLimits::default(),
		)?;
		let limits = InterpreterLimits {
			steps: 25,
			..InterpreterLimits::default()
		};
		for index in [1.0, 0.0, -1.0] {
			let error = admit(&checked, limits, 5, NonZeroUsize::MIN, &[index])?
				.err()
				.or_fail()?;
			match index {
				1.0 => verify_true!(matches!(
					error.cause,
					RuntimeCause::Value(ValueError::Index {
						index: 1,
						length: 1
					})
				))?,
				_ if short => verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?,
				_ => verify_true!(matches!(error.cause, RuntimeCause::Alias))?,
			}
			verify_eq!(
				error.span.or_fail()?.range().start,
				source.find("barrier").or_fail()?
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn reversing_shared_calls_restores_each_binding_including_negative_zero() -> Result<()> {
	let source = r#"gate pick(t) q {
        if (bool("01"[0])) { pow({{1,2},{3,4}}[0,-1]) @ rz(-t) q; gphase(2); }
    }
    gate pair(t) q { pick(t) q; pick(t+2.0) q; }
    qubit q; inv @ pair(0.0) q;"#;
	let checked = check(source, CompileLimits::default())?;
	let mut bindings = Bindings::new::<io::Error>(&checked, InterpreterLimits::default())?;
	let (call, location) = site(&checked, NonZeroUsize::MIN, &[0.0], None)?;
	let progress = Progress {
		context: std::slice::from_ref(&location.context),
		steps: 5,
		instruction: location.instruction,
		span: location.span,
		completed_measurements: 0,
		completed_resets: 0,
	};
	let admitted = bindings.admit::<io::Error>(call, progress)?;
	let (broadcast, mut replay) = admitted.into_replay();
	verify_eq!(broadcast.steps(), 6)?;
	for (site, expected) in [(1, -2.0f64), (0, -0.0), (1, -2.0)] {
		replay.enter(site, 0).or_fail()?;
		verify_eq!(replay.phase(0).or_fail()?.to_bits(), 2.0f64.to_bits())?;
		verify_eq!(
			replay.gate_argument(0, 0).or_fail()?.to_bits(),
			expected.to_bits()
		)?;
		replay.leave().or_fail()?;
	}
	Ok(())
}
