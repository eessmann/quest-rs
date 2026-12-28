//! Retained source checkpoints, execution order and failed imports.
use super::*;

fn import_gate(text: &str, name: &str, captures: &Captures) -> Result<Routine<Unitary>> {
	let (input, files) = template(text)?;
	let library = input.invoke(captures, &[], &files)?;
	let id = library
		.verified()
		.program()
		.routines
		.iter()
		.find(|row| row.name == name)
		.or_fail()?
		.id;
	Ok(library.routine(id)?)
}

#[gtest]
fn nested_source_preserves_rebased_arguments_and_first_arithmetic_failure() -> Result<()> {
	use crate::{classical::ValueError, vm::RuntimeCause};
	let outer = import_gate(
		"gate leaf(t) a { rz(capture_0/t) a; }
 gate both(t) a { x a; leaf(t) a; leaf(t-1.0) a; rz(sqrt(t-2.0)) a; }",
		"both",
		&captures(0.5)?,
	)?;
	let (input, files) = template(
		"routine step(t)[1] = capture_0;
 qubit a; qubit b; bit before=measure b; reset b;
 negctrl @ adjoint @ step(capture_1) b,a;",
	)?;
	let args = [Argument::routine(0, outer)];
	for (t, fails) in [(1.0, true), (3.0, false)] {
		let caller = input.invoke(&captures(t)?, &args, &files)?;
		let text = caller.export_source(ExportLimits::default())?;
		let fresh = reimport(&text)?;
		for owner in [&caller, &fresh] {
			let entry = owner.verified().runnable().or_fail()?;
			let limits = InterpreterLimits::default();
			let dispatch = prepare_dispatch(entry, limits)?;
			let inputs = RunInputs::default();
			for replay in [false, true] {
				let mut state = Vector::new(2, 0, 73);
				let result = if replay {
					direct::run_prepared(entry, &dispatch, &mut state, &inputs, limits)
				} else {
					direct::run(entry, &mut state, &inputs, limits)
				};
				if fails {
					let error = result.err().or_fail()?;
					verify_true!(matches!(
						error.cause,
						RuntimeCause::Value(ValueError::DivisionByZero)
					))?;
					verify_eq!(
						(error.completed_measurements, error.completed_resets),
						(1, 1)
					)?;
				} else {
					let result = result?;
					verify_eq!(
						(result.completed_measurements, result.completed_resets),
						(1, 1)
					)?;
					state.check(&[(1, C::cis(17.0 / 24.0))])?;
				}
			}
		}
	}
	Ok(())
}

#[gtest]
fn refusals_locate_unused_imports_and_name_the_unrepresentable_operation() -> Result<()> {
	use crate::{
		DiagnosticCause, SourceMap, Stage,
		semantic::builder::{Builder, QubitParameter, imports::ProcedureImports as _},
	};
	let (input, files) = template("routine action(t)[1] = capture_0;")?;
	let mut fence = QuantumRegionBuilder::new(1, 0)?;
	fence.parameter("t")?;
	fence.barrier(&[fence.qubit(0)?])?;
	let limits = CompileLimits::default();
	let blocked = Routine::<Unitary>::from_region(&fence.finish()?, limits)?;
	let mut exact = QuantumRegionBuilder::new(1, 0)?;
	let parameter = Angle::parameter(exact.parameter("theta")?)?;
	let shifted = parameter
		.added(&Angle::pi(1, 1)?)?
		.scaled_ratio((1_u64 << 52).into(), 1.into())?;
	let cancelled = shifted.added(&shifted.negated()?)?;
	exact.global_phase(cancelled, &[])?;
	let checked = Routine::<Unitary>::from_region(&exact.finish()?, limits)?;
	let weakened: Routine<crate::Numerical> = turn()?.into();
	for (arg, reason) in [
		(Argument::routine(0, blocked.repeat(0)?), "fence"),
		(Argument::routine(0, checked), "exact angle"),
		(Argument::routine(0, weakened), "numerical"),
	] {
		let caller = input.invoke(&Captures::default(), &[arg], &files)?;
		let error = caller
			.export_source(ExportLimits::default())
			.err()
			.or_fail()?;
		verify_eq!(error.stage, Stage::Export)?;
		verify_true!(matches!(
			error.cause,
			DiagnosticCause::UnsupportedCapability { .. }
		))?;
		verify_true!(error.message.contains("action") && error.message.contains(reason))?;
		verify_eq!(
			error.sources.slice(error.occurrence.or_fail()?)?,
			"capture_0"
		)?;
	}
	let mut caller = Builder::new()?;
	let (library, files) = template("def clear(qubit q) {reset q;}")?;
	let lib = library.invoke(&Captures::default(), &[], &files)?;
	let row = lib
		.verified()
		.program()
		.routines
		.iter()
		.find(|row| row.name == "clear")
		.or_fail()?;
	caller.import_procedure("erase", QubitParameter, lib.routine(row.id)?)?;
	let (files, limits) = Files::new(SourceMap::default(), vec![], limits)?;
	let invocation = Invocation::structured(caller, &Captures::default(), &files, limits)?;
	let error = invocation
		.export_source(ExportLimits::default())
		.err()
		.or_fail()?;
	verify_true!(error.message.contains("erase") && error.message.contains("effectful"))
}

fn first_failure(
	source: &Invocation,
	limits: InterpreterLimits,
	expected: impl Fn(&crate::vm::RuntimeCause<std::io::Error>) -> bool,
) -> Result<()> {
	let entry = source.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, limits)?;
	let inputs = RunInputs::default();
	for prepared in [false, true] {
		let mut state = Vector::new(1, 0, 73);
		let result = if prepared {
			direct::run_prepared(entry, &dispatch, &mut state, &inputs, limits)
		} else {
			direct::run(entry, &mut state, &inputs, limits)
		};
		let err = result.err().or_fail()?;
		expect_true!(expected(&err.cause), "{err:?}");
		verify_eq!((err.completed_measurements, err.completed_resets), (0, 0))?;
	}
	Ok(())
}

#[gtest]
fn source_bounds_precede_alias_at_zero_and_source_barriers_still_fail() -> Result<()> {
	use crate::{classical::ValueError, vm::RuntimeCause};
	let gate = import_gate(
		"gate conflict(t) a { pow(0) @ cx a[int(t)],a[int(t)-1]; }",
		"conflict",
		&Captures::default(),
	)?;
	let (input, files) = template("routine alias(t)[1] = capture_0; qubit q; alias(capture_1) q;")?;
	for value in [0.0, 1.0] {
		let caller = input.invoke(
			&captures(value)?,
			&[Argument::routine(0, gate.clone())],
			&files,
		)?;
		let fresh = reimport(&caller.export_source(ExportLimits::default())?)?;
		for owner in [&caller, &fresh] {
			first_failure(owner, InterpreterLimits::default(), |cause| {
				if value == 0.0 {
					matches!(cause, RuntimeCause::Alias)
				} else {
					matches!(
						cause,
						RuntimeCause::Value(ValueError::Index {
							index: 1,
							length: 1
						})
					)
				}
			})?;
		}
	}
	for (library, before, at) in [
		("gate stop a { barrier a; }", 7, 8),
		("gate stop a { pow(1) @ x a; barrier a; }", 10, 11),
	] {
		let gate = import_gate(library, "stop", &Captures::default())?;
		let (input, files) = template("routine blocked[1] = capture_0; qubit q; blocked q;")?;
		let caller = input.invoke(&Captures::default(), &[Argument::routine(0, gate)], &files)?;
		let fresh = reimport(&caller.export_source(ExportLimits::default())?)?;
		for owner in [&caller, &fresh] {
			first_failure(
				owner,
				InterpreterLimits {
					steps: before,
					..InterpreterLimits::default()
				},
				|cause| matches!(cause, RuntimeCause::StepLimit),
			)?;
			first_failure(
				owner,
				InterpreterLimits {
					steps: at,
					..InterpreterLimits::default()
				},
				|cause| {
					matches!(
						cause,
						RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
					)
				},
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn a_new_import_of_an_edited_source_gate_keeps_its_detached_checks() -> Result<()> {
	use crate::{
		classical::ValueError,
		ssa::{RoutineBody, gate_edits::GateEdit},
		vm::RuntimeCause,
	};
	let (library, files) = template("gate pair(t) a { rz(1.0/t) a; inv @ rz(1.0/t) a; x a; }")?;
	let lib = library.invoke(&Captures::default(), &[], &files)?;
	let owner = lib.verified();
	let row = owner
		.program()
		.routines
		.iter()
		.find(|row| row.name == "pair")
		.or_fail()?;
	let RoutineBody::Coherent(body) = &row.body else {
		return fail!("expected a gate");
	};
	let block = owner.block_handle(body.bindings.or_fail()?).or_fail()?;
	let edited = owner.edit_gates(
		&[GateEdit {
			block,
			positions: vec![0, 1],
			gates: vec![],
			interface: None,
		}],
		CompileLimits::default(),
	)?;
	let gate = Routine::<Unitary>::from_verified(&edited.program, row.id)?;
	let (input, files) =
		template("routine wrapper(t)[1] = capture_0; qubit q; wrapper(capture_1) q;")?;
	for value in [2.0, 0.0] {
		let caller = input.invoke(
			&captures(value)?,
			&[Argument::routine(0, gate.clone())],
			&files,
		)?;
		let fresh = reimport(&caller.export_source(ExportLimits::default())?)?;
		for source in [&caller, &fresh] {
			if value == 0.0 {
				first_failure(source, InterpreterLimits::default(), |cause| {
					matches!(cause, RuntimeCause::Value(ValueError::DivisionByZero))
				})?;
			} else {
				columns(source, 1, |i| vec![(i ^ 1, C::ONE)])?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn an_angle_argument_uses_the_gate_conversion_in_a_nested_import() -> Result<()> {
	let gate = import_gate(
		r#"gate rotate(t) a { rz(t) a; }
 gate half a { rotate(angle[8]("10000000")) a; }"#,
		"half",
		&Captures::default(),
	)?;
	let (input, files) = template("routine pulse[1] = capture_0; qubit q; pulse q;")?;
	let caller = input.invoke(&Captures::default(), &[Argument::routine(0, gate)], &files)?;
	let fresh = reimport(&caller.export_source(ExportLimits::default())?)?;
	for source in [&caller, &fresh] {
		columns(source, 1, |i| {
			vec![(
				i,
				C::cis(if i == 0 {
					-std::f64::consts::FRAC_PI_2
				} else {
					std::f64::consts::FRAC_PI_2
				}),
			)]
		})?;
	}
	Ok(())
}

#[gtest]
fn an_imported_builtin_keeps_its_meaning_across_a_name_collision() -> Result<()> {
	let gate = import_gate(
		"gate pulse(t) a { rz(sqrt(t)) a; }",
		"pulse",
		&Captures::default(),
	)?;
	let (input, files) = template("routine sqrt(t)[1] = capture_0; qubit q; sqrt(0.25) q;")?;
	let args = [Argument::routine(0, gate)];
	let owner = input.invoke(&Captures::default(), &args, &files)?;
	let text = owner.export_source(ExportLimits::default())?;
	let fresh = reimport(&text)?;
	columns(&fresh, 1, |i| {
		vec![(i, C::cis(if i == 0 { -0.25 } else { 0.25 }))]
	})?;
	let (input, files) = template(
		"gate sqrt a { x a; } routine imported(t)[1] = capture_0; qubit q; imported(0.25) q;",
	)?;
	let owner = input.invoke(&Captures::default(), &args, &files)?;
	let error = owner
		.export_source(ExportLimits::default())
		.err()
		.or_fail()?;
	verify_true!(error.message.contains("imported") && error.message.contains("sqrt"))
}
