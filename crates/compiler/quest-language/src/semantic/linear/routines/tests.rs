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
