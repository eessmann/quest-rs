use crate::{
	SourceId, SourceSnapshot,
	semantic::{CompileLimits, compile},
	syntax::parse_source,
};
use googletest::prelude::*;

fn check(text: &str, limits: CompileLimits) -> Result<crate::ssa::VerifiedRoutineProgram> {
	let source = SourceSnapshot::new(SourceId::new(1), "routines", text);
	let syntax = parse_source(&source)?;
	let draft = compile::compile(&syntax, limits)?;
	Ok(super::lower(draft, limits)?.program.verify(limits)?)
}

#[gtest]
fn a_signed_runtime_broadcast_enters_the_nested_definition_once_per_level() -> Result<()> {
	let source = include_str!("../../../vm/reference/corpus/runner/nested_call.qasm");
	let checked = check(source, CompileLimits::default())?;
	verify_true!(checked.reachable_reset())?;
	verify_eq!(checked.call_frames(checked.program().entry), Some(3))
}

#[gtest]
fn removing_or_reordering_a_count_check_invalidates_the_candidate() -> Result<()> {
	use crate::ssa::{Check, InstructionKind};
	let source = include_str!("../../../vm/reference/corpus/runner/counted.qasm");
	let limits = CompileLimits::default();
	let original = check(source, limits)?;
	for (occurrence, remove) in [(0, true), (1, true), (0, false), (1, false)] {
		let mut candidate = original.program().clone();
		let checks = candidate
			.blocks
			.iter_mut()
			.flat_map(|b| &mut b.instructions)
			.filter_map(|item| match &mut item.kind {
				InstructionKind::CheckedTake { checks } => Some(checks),
				_ => None,
			})
			.nth(occurrence)
			.or_fail()?;
		if remove {
			checks.retain(|c| !matches!(c, Check::Power(_)));
		} else {
			checks.rotate_left(1);
		}
		verify_true!(candidate.verify(limits).is_err())?;
	}
	Ok(())
}

#[gtest]
fn repeated_uses_of_one_count_input_each_consume_verification_work() -> Result<()> {
	use crate::{
		diagnostic::ResourceKind,
		ssa::{InstructionKind, Repetition},
	};
	let source = "input int count; qubit q; pow(count) @ x q;";
	let limits = CompileLimits {
		nodes: 512,
		..CompileLimits::default()
	};
	let checked = check(source, limits)?;
	let mut changed = checked.program().clone();
	let factors = changed
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Gate { modifiers, .. } => match &mut modifiers.repeat {
				Repetition::Loop(factors) => Some(factors),
				Repetition::Fixed(_) => None,
			},
			_ => None,
		})
		.or_fail()?;
	let factor = *factors.first().or_fail()?;
	factors.resize(limits.nodes, factor);
	let usage = changed
		.clone()
		.verify(limits)
		.err()
		.or_fail()?
		.resource
		.or_fail()?;
	verify_eq!(usage.resource, ResourceKind::CompileNodes)?;
	let exact = CompileLimits {
		nodes: usize::try_from(usage.requested)?,
		..limits
	};
	changed.clone().verify(exact)?;
	verify_true!(
		changed
			.verify(CompileLimits {
				nodes: exact.nodes.checked_sub(1).or_fail()?,
				..limits
			})
			.is_err()
	)
}

#[gtest]
fn runtime_powers_admit_a_whole_broadcast_then_visit_the_lanes_in_source_order() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		ssa::InstructionKind,
		vm::{RuntimeCause, repetition::BoundPower},
	};
	use std::num::NonZeroUsize;
	let source = include_str!("../../../vm/reference/corpus/runner/counted.qasm");
	let program = check(source, CompileLimits::default())?;
	let width = NonZeroUsize::new(2).or_fail()?;
	for count in [2_i32, -2, 0] {
		let input = ScalarValue::signed(Width::new(64)?, i128::from(count))?;
		let mut visits = Vec::new();
		let mut steps = 0_usize;
		for item in program
			.program()
			.blocks
			.iter()
			.flat_map(|b| &b.instructions)
		{
			let (call, modifiers) = match &item.kind {
				InstructionKind::Call { modifiers, .. } => (true, modifiers),
				InstructionKind::Gate { modifiers, .. } => (false, modifiers),
				_ => continue,
			};
			let power = BoundPower::bind::<std::io::Error>(modifiers, |_| Ok(input)).or_fail()?;
			// The gate definition has two effects on each of two lanes.
			let admit = |remaining| {
				if call {
					power.call::<std::io::Error>(width, 4, remaining)
				} else {
					power.builtin::<std::io::Error>(width, remaining)
				}
			};
			let limit: usize = if count == 0 {
				0
			} else if call {
				8
			} else {
				4
			};
			if let Some(short) = limit.checked_sub(1) {
				verify_true!(matches!(admit(short), Err(RuntimeCause::StepLimit)))?;
			}
			let broadcast = admit(limit).or_fail()?;
			steps = steps.checked_add(broadcast.steps()).or_fail()?;
			visits.extend(broadcast.lanes());
		}
		// pow(count) @ pow(-1) reverses the whole user call on positive
		// inputs. A builtin adjoint keeps the forward broadcast order.
		let expected = match count {
			2 => vec![
				(1, true),
				(0, true),
				(1, true),
				(0, true),
				(0, false),
				(1, false),
				(0, false),
				(1, false),
			],
			-2 => vec![
				(0, false),
				(1, false),
				(0, false),
				(1, false),
				(0, true),
				(1, true),
				(0, true),
				(1, true),
			],
			_ => vec![],
		};
		verify_eq!(visits, expected)?;
		verify_eq!(steps, if count == 0 { 0 } else { 12 })?;
	}
	Ok(())
}

#[gtest]
fn a_runtime_zero_prevents_later_overflow_but_cannot_repair_earlier_overflow() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		ssa::InstructionKind,
		vm::{RuntimeCause, repetition::BoundPower},
	};
	use std::{io, num::NonZeroUsize};
	let source = include_str!("../../../vm/reference/corpus/runner/nested_call.qasm");
	let bind = |expression: &str, count| -> Result<_> {
		let input = ScalarValue::signed(Width::new(64)?, count)?;
		let program = check(
			&source.replace("pow(count)", expression),
			CompileLimits::default(),
		)?;
		let modifiers = program
			.program()
			.blocks
			.iter()
			.flat_map(|b| &b.instructions)
			.find_map(|item| match &item.kind {
				InstructionKind::Call { modifiers, .. } => Some(modifiers),
				_ => None,
			})
			.or_fail()?;
		Ok(BoundPower::bind::<io::Error>(modifiers, |_| Ok(input)))
	};
	// 2^64 fits the signed product but cannot become a loop count.
	// Multiplying it by itself overflows even the signed product.
	let wide = "pow(4294967296) @ pow(4294967296)";
	let power = format!("{wide} @ pow(count)");
	let width = NonZeroUsize::new(2).or_fail()?;
	let zero = bind(&power, 0)?.or_fail()?;
	verify_eq!(
		zero.call::<io::Error>(width, 4, 0)
			.or_fail()?
			.lanes()
			.next(),
		None
	)?;
	verify_true!(matches!(bind(&power, 1)?, Err(RuntimeCause::StepLimit)))?;
	verify_true!(matches!(
		bind(&format!("{wide} @ {wide} @ pow(count)"), 0)?,
		Err(RuntimeCause::StepLimit)
	))?;
	bind(&format!("pow(count) @ {wide} @ {wide}"), 0)?.or_fail()?;
	// The magnitude of INT64_MIN fits a 64-bit count. Two lanes do
	// not fit the step budget. An empty call still has no replay work.
	let large = bind("pow(count)", i128::from(i64::MIN))?.or_fail()?;
	verify_true!(matches!(
		large.builtin::<io::Error>(width, usize::MAX),
		Err(RuntimeCause::StepLimit)
	))?;
	verify_eq!(
		large
			.call::<io::Error>(width, 0, 0)
			.or_fail()?
			.lanes()
			.next(),
		None
	)
}

#[gtest]
fn procedure_calls_preserve_inputs_results_resets_and_register_positions() -> Result<()> {
	let program = check(
		"def read(qubit q) -> bit { reset q; return measure q; }
         def use_wire(qubit q) -> bit { return read(q); }
         input int i; input bool choice; qubit[3] q; output bit b;
         if (choice) { b = use_wire(q[i]); } else { b = measure q[1]; }",
		CompileLimits::default(),
	)?;
	verify_true!(program.reachable_reset())?;
	verify_eq!(program.call_frames(program.program().entry), Some(3))
}

#[gtest]
fn shared_calls_use_only_the_selected_static_paths_and_one_frame_per_level() -> Result<()> {
	let program = check(
		"gate leaf a, b { cx b, a; }
         gate extra a, b { leaf a, b; }
         gate pair a, b, c, d {
             if (sqrt(4.0) == 2.0) { negctrl @ ctrl @ inv @ pow(-2) @ leaf d, a, c, b; }
             else { extra b, d; }
             pow(0) @ leaf b, c;
         }
         input int i; qubit[5] q;
         ctrl @ pow(2) @ pair q[4], q[1], q[2], q[3], q[i];",
		CompileLimits::default(),
	)?;
	verify_eq!(program.call_frames(program.program().entry), Some(3))
}

#[gtest]
fn phases_and_radians_keep_one_admission_cost_at_zero_one_and_a_million() -> Result<()> {
	let text = include_str!("../../../vm/reference/corpus/runner/static_phase.qasm");
	let admit = |count| {
		check(
			&text.replace("pow(3)", &format!("pow({count})")),
			CompileLimits::default(),
		)
	};
	let once = admit(1)?.retained_bytes();
	verify_eq!(admit(0)?.retained_bytes(), once)?;
	verify_eq!(admit(1_000_000)?.retained_bytes(), once)
}

#[gtest]
fn selected_array_literals_are_checked_before_becoming_repeat_counts() -> Result<()> {
	use crate::ssa::InstructionKind;
	let limits = CompileLimits::default();
	let checked = check(
		r#"gate pick q { if (bool("01"[0])) { pow({{1, 2}, {3, 4}}[0, -1]) @ x q; } } qubit q; pick q;"#,
		limits,
	)?;
	// Editing a previously admitted literal must invalidate its dimensions.
	let mut changed = checked.program().clone();
	let values = changed
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|instruction| match &mut instruction.kind {
			InstructionKind::Array { values } => Some(values),
			_ => None,
		})
		.or_fail()?;
	values.pop();
	verify_true!(changed.verify(limits).is_err())
}

#[gtest]
fn an_indexed_barrier_inside_a_gate_remains_caller_work() -> Result<()> {
	let program = check(
		"gate fenced(index) a { barrier a,a,a[int(index)]; }
         qubit q; fenced(1.0) q;",
		CompileLimits::default(),
	)?;
	verify_eq!(program.call_frames(program.program().entry), Some(2))
}

#[gtest]
fn potentially_aliased_indices_still_require_caller_checks_at_zero_power() -> Result<()> {
	check(
		"gate both(t) a { cx a[int(t)],a[int(t)-1]; } qubit q; pow(0) @ both(0.0) q;",
		CompileLimits::default(),
	)?;
	Ok(())
}

#[gtest]
fn power_products_check_every_factor_before_narrowing_the_final_magnitude() -> Result<()> {
	use crate::semantic::ErrorKind;
	let text = include_str!("../../../vm/reference/corpus/runner/static_phase.qasm");
	let factors = "pow(4294967296) @ pow(4294967296)";
	let replace = |power: &str| {
		text.replace(
			"ctrl @ negctrl @ inv @ pow(3)",
			&format!("{power} @ ctrl @ negctrl @ inv"),
		)
	};
	let limits = CompileLimits::default();
	// 2^64 multiplied by zero still gives a representable count. 2^128
	// overflows the source accumulator even before a later zero.
	check(&replace(&format!("{factors} @ pow(0)")), limits)?;
	for (power, message) in [
		(factors.to_string(), "gate repetition count overflow"),
		(
			format!("{factors} @ {factors} @ pow(0)"),
			"gate power product overflow",
		),
	] {
		let source = SourceSnapshot::new(SourceId::new(1), "powers", replace(&power));
		let draft = compile::compile(&parse_source(&source)?, limits)?;
		let error = super::lower(draft, limits).err().or_fail()?;
		verify_eq!(error.kind, ErrorKind::Resource)?;
		verify_eq!(error.message.as_str(), message)?;
		verify_eq!(source.slice(error.span.or_fail()?)?, "pow")?;
	}
	Ok(())
}

#[gtest]
fn every_definition_must_fit_before_the_table_is_built() -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let text = include_str!("../../../vm/reference/corpus/runner/static_phase.qasm");
	// The effectful entry and two definitions with caller arithmetic
	// need five blocks, regardless of the fixed repeat count.
	let limits = CompileLimits {
		blocks: 5,
		..CompileLimits::default()
	};
	for count in [1, 1_000_000] {
		let source = text.replace("pow(3)", &format!("pow({count})"));
		check(&source, limits)?;
		let short = CompileLimits {
			blocks: 4,
			..limits
		};
		let source = SourceSnapshot::new(SourceId::new(1), "limits", source);
		let draft = compile::compile(&parse_source(&source)?, short)?;
		let error = super::lower(draft, short)
			.err()
			.or_fail()?
			.resource
			.or_fail()?;
		verify_eq!(error.resource, ResourceKind::CompileBlocks)?;
		verify_eq!(error.requested, 5)?;
	}
	Ok(())
}
