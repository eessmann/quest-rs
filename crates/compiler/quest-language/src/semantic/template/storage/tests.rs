use super::{encode, load};
use crate::{
	MatrixPolicy,
	classical::{FloatWidth, ScalarValue},
	semantic::{CompileLimits, stored::tests::template},
	ssa::Captures,
	vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
};
use googletest::prelude::*;

#[gtest]
fn one_fresh_publication_runs_different_inputs_and_rejects_foreign_dispatch() -> Result<()> {
	let (source, files) =
		template("input bool flag; output float answer = capture_0; if (flag) { answer = 1.0; }")?;
	let scalar = |v| ScalarValue::floating(FloatWidth::F64, v);
	let captures = Captures {
		scalars: [scalar(-0.0)?].into(),
		..Captures::default()
	};
	let original = source.invoke(&captures, &[], &files)?;
	let limits = CompileLimits::default();
	let (bytes, _) = encode(&original, original.verified(), limits)?;
	let read = || load(&bytes, limits, MatrixPolicy::default(), 0);
	let (restored, current, _) = read()?.into_parts();
	let (_, second, _) = read()?.into_parts();
	let entry = current.runnable().or_fail()?;
	let run = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, run)?;
	for flag in [true, false] {
		let mut inputs = RunInputs::default();
		inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(flag)))?;
		let out = direct::run_prepared(
			restored.verified().runnable().or_fail()?,
			&dispatch,
			&mut crate::semantic::stored::tests::NoEffects,
			&inputs,
			run,
		)?;
		verify_eq!(
			out.outputs.get("answer"),
			Some(&ClassicalValue::Scalar(scalar(if flag {
				1.0
			} else {
				-0.0
			})?))
		)?;
		for stale in [original.verified(), &second] {
			verify_true!(
				direct::run_prepared(
					stale.runnable().or_fail()?,
					&dispatch,
					&mut crate::semantic::stored::tests::NoEffects,
					&inputs,
					run
				)
				.is_err()
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn edited_execution_can_drop_a_definition_but_cannot_replace_its_bank() -> Result<()> {
	let (source, files) = template("gate unused q { } output float angle = capture_0;")?;
	let bank = Captures {
		scalars: [ScalarValue::floating(FloatWidth::F64, -0.0)?].into(),
		..Captures::default()
	};
	let original = source.invoke(&bank, &[], &files)?;
	let limits = CompileLimits::default();
	let program = original.verified();
	let pruned = program.prune(&[], limits)?;
	verify_lt!(
		pruned.program().routines.len(),
		program.program().routines.len()
	)?;
	let equal = program
		.program()
		.clone()
		.verify_with_captures(bank.clone(), limits)?;
	for edited in [&equal, &pruned] {
		let (bytes, _) = encode(&original, edited, limits)?;
		let (origin, current, left) =
			load(&bytes, limits, MatrixPolicy::default(), 0)?.into_parts();
		verify_lt!(left.nodes, limits.nodes)?;
		verify_eq!(
			current.program().routines.len(),
			edited.program().routines.len()
		)?;
		let entry = origin.verified().runnable().or_fail()?;
		let run = InterpreterLimits::default();
		let foreign = direct::prepared::prepare_dispatch(entry, run)?;
		verify_true!(
			direct::run_prepared(
				current.runnable().or_fail()?,
				&foreign,
				&mut crate::semantic::stored::tests::NoEffects,
				&RunInputs::default(),
				run
			)
			.is_err()
		)?;
		let output = direct::run(
			current.runnable().or_fail()?,
			&mut crate::semantic::stored::tests::NoEffects,
			&RunInputs::default(),
			run,
		)?;
		verify_eq!(
			output.outputs.get("angle"),
			Some(&ClassicalValue::Scalar(ScalarValue::floating(
				FloatWidth::F64,
				-0.0
			)?))
		)?;
	}
	let mut replaced = bank.clone();
	replaced.scalars = bank.scalars.to_vec().into();
	let other = program
		.program()
		.clone()
		.verify_with_captures(replaced, limits)?;
	verify_true!(encode(&original, &other, limits).is_err())
}

use crate::{
	Angle, Routine, Unitary,
	quantum::QuantumRegionBuilder,
	semantic::template::{Argument, Invocation},
};

fn checked(text: &str, handles: Vec<Routine<Unitary>>) -> Result<Invocation> {
	let (source, files) = template(text)?;
	let args = handles
		.into_iter()
		.enumerate()
		.map(|(i, h)| Argument::routine(i, h))
		.collect::<Vec<_>>();
	Ok(source.invoke(&Captures::default(), &args, &files)?)
}
fn extract(input: &Invocation, index: usize) -> Result<Routine<Unitary>> {
	Ok(input.routine(input.verified().program().routine_id(index))?)
}

#[gtest]
fn one_shared_leaf_and_an_independent_equal_leaf_keep_their_origins() -> Result<()> {
	let limits = CompileLimits::default();
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	finite.global_phase(Angle::radians(0.5)?, &[])?;
	let leaf = Routine::<Unitary>::from_region(&finite.finish()?, limits)?;
	let wrap = |h| {
		checked(
			"routine child[1] = capture_0; gate wrap a { child a; }",
			vec![h],
		)
	};
	let left = extract(&wrap(leaf.clone())?, 1)?;
	let right = extract(&wrap(leaf.clone())?, 1)?;
	let mut extra = QuantumRegionBuilder::new(1, 0)?;
	extra.global_phase(Angle::radians(0.5)?, &[])?;
	let equal = Routine::<Unitary>::from_region(&extra.finish()?, limits)?;
	let source = "routine left[1] = capture_0; routine right[1] = capture_1; routine alias_a[1] = capture_2; routine alias_b[1] = capture_3; routine other[1] = capture_4; qubit q; left q; right q;";
	let original = checked(
		source,
		vec![left.adjoint(), right, leaf.clone(), leaf, equal],
	)?;
	let pruned = original.verified().prune(&[], limits)?;
	verify_lt!(
		pruned.program().routines.len(),
		original.verified().program().routines.len()
	)?;
	let (bytes, _) = encode(&original, &pruned, limits)?;
	let read = || load(&bytes, limits, MatrixPolicy::default(), 0);
	let (restored, current, _) = read()?.into_parts();
	let (second, _, _) = read()?.into_parts();
	let [_, _, a, b, c] = restored.declarations() else {
		return Err(std::io::Error::other("lost declaration").into());
	};
	verify_eq!(a, b)?;
	verify_eq!(restored.finite_certificates().count(), 2)?;
	verify_ne!(a, c)?;
	verify_true!(second.routine::<Unitary>(*a).is_err())?;
	verify_eq!(
		restored
			.routine::<Unitary>(*a)?
			.finite_history()
			.or_fail()?
			.schedule()
			.count(),
		1
	)?;
	let owners = |inv: &Invocation| -> Result<_> {
		let mut seen = std::collections::BTreeSet::new();
		for span in inv
			.verified()
			.program()
			.source
			.iter()
			.flatten()
			.flat_map(|s| &s.path)
			.flat_map(|p| &p.steps)
			.filter_map(|s| s.span)
		{
			let (Some(owner), id) = inv.source_origin(span.source()).or_fail()? else {
				continue;
			};
			let files = inv.files(owner).or_fail()?;
			verify_eq!(id, crate::SourceId::new(u64::MAX))?;
			verify_true!(
				files
					.sources()
					.get(id)
					.or_fail()?
					.text()
					.contains("gate wrap")
			)?;
			seen.insert(owner);
		}
		Ok(seen)
	};
	verify_eq!(owners(&restored)?.len(), 2)?;
	verify_true!(owners(&restored)?.is_disjoint(&owners(&second)?))?;
	let (again, _) = encode(&restored, &current, limits)?;
	let _ = load(&again, limits, MatrixPolicy::default(), 0)?;
	Ok(())
}

/// Substitute just the first changed byte of an independently admitted
/// alternative. The reader must reject the broken correspondence even
/// though either complete publication would work.
fn single_change(first: &[u8], second: &[u8]) -> Result<Vec<u8>> {
	let mut change = first.to_vec();
	let (value, &other) = change
		.iter_mut()
		.zip(second)
		.find(|(a, b)| **a != **b)
		.or_fail()?;
	*value = other;
	Ok(change)
}
#[gtest]
fn a_used_modifier_and_an_unused_width_still_belong_to_the_checked_caller() -> Result<()> {
	let limits = CompileLimits::default();
	let saved = |width, repeat| -> Result<_> {
		let (source, _) = template(&format!(
			"routine unused[{width}] = capture_0; gate f q {{ }} qubit q; pow({repeat}) @ f q;"
		))?;
		let handle = Routine::<Unitary>::from_region(
			&QuantumRegionBuilder::new(width, 0)?.finish()?,
			limits,
		)?;
		let (files, _) =
			crate::semantic::template::Files::new(crate::SourceMap::default(), vec![], limits)?;
		let original = source.invoke(
			&Captures::default(),
			&[Argument::routine(0, handle)],
			&files,
		)?;
		Ok(encode(&original, original.verified(), limits)?.0)
	};
	let read = |bytes: &[u8]| load(bytes, limits, MatrixPolicy::default(), 0);
	let original = saved(1, 1)?;
	for other in [saved(2, 1)?, saved(1, 2)?] {
		read(&other)?;
		let fault = single_change(&original, &other)?;
		verify_true!(read(&fault).is_err())?;
		read(&original)?;
	}
	Ok(())
}

mod structured;

#[gtest]
fn an_unused_alias_cannot_be_redirected_to_an_equally_typed_local_gate() -> Result<()> {
	let limits = CompileLimits::default();
	let empty = || -> Result<_> {
		Ok(Routine::<Unitary>::from_region(
			&QuantumRegionBuilder::new(1, 0)?.finish()?,
			limits,
		)?)
	};
	let (a, b) = (empty()?, empty()?);
	let saved = |middle| -> Result<_> {
		let input = checked(
			"gate local q { } routine a[1] = capture_0; routine b[1] = capture_1; routine c[1] = capture_2;",
			vec![a.clone(), middle, b.clone()],
		)?;
		Ok(encode(&input, input.verified(), limits)?.0)
	};
	let first = saved(a.clone())?;
	let second = saved(b.clone())?;
	let read = |bytes: &[u8]| load(bytes, limits, MatrixPolicy::default(), 0);
	let (source, _, _) = read(&first)?.into_parts();
	read(&second)?;
	let local = source
		.verified()
		.program()
		.routines
		.iter()
		.find(|r| r.name == "local")
		.or_fail()?
		.id;
	// The alternatives differ only in which previously defined entry
	// the unused alias names. Keep its kind and width correct.
	let delta = first
		.iter()
		.zip(&second)
		.enumerate()
		.filter_map(|(i, (x, y))| (x != y).then_some(i))
		.collect::<Vec<_>>();
	let [index] = delta.as_slice() else {
		return fail!("unexpected alias alternatives");
	};
	for wrong in [u8::try_from(local.index())?, u8::MAX] {
		let mut data = first.clone();
		*data.get_mut(*index).or_fail()? = wrong;
		verify_eq!(
			read(&data).err().or_fail()?.kind,
			crate::semantic::ErrorKind::InvalidIr
		)?;
	}
	Ok(())
}

#[gtest]
fn the_last_of_1024_bindings_keeps_its_imported_location_after_pruning() -> Result<()> {
	use crate::{classical::ValueError, semantic::stored::tests::NoEffects, vm::RuntimeCause};
	let text = include_str!("../../../vm/reference/corpus/runner/shared.qasm");
	let library = checked(text, vec![])?;
	let level = library
		.verified()
		.program()
		.routines
		.iter()
		.find(|r| r.name == "level10")
		.or_fail()?;
	let syntax = "gate unused a { } routine root(t)[1] = capture_0; qubit flag; qubit data; inv @ negctrl @ root(1023.0) flag, data;";
	let (template, files) = template(syntax)?;
	let original = template.invoke(
		&Captures::default(),
		&[Argument::unitary(0, library.routine(level.id)?)],
		&files,
	)?;
	let limits = CompileLimits::default();
	let edited = original.verified().prune(&[], limits)?;
	verify_lt!(
		edited.program().routines.len(),
		original.verified().program().routines.len()
	)?;
	let (bytes, _) = encode(&original, &edited, limits)?;
	let read = |bytes: &[u8]| load(bytes, limits, MatrixPolicy::default(), 0);
	let (source, current, _) = read(&bytes)?.into_parts();
	let inputs = RunInputs::default();
	let mut blocks = None;
	let (again, _) = encode(&source, &current, limits)?;
	let (loaded, replayed, _) = read(&again)?.into_parts();
	for (source, owner) in [
		(&source, source.verified()),
		(&source, &current),
		(&loaded, &replayed),
	] {
		let entry = owner.runnable().or_fail()?;
		let dispatch = direct::prepared::prepare_dispatch(entry, InterpreterLimits::default())?;
		// Six caller steps, 1024*10 leaf steps, 1023*9 splitter steps,
		// 10*2048 replays less 3 leaf steps, 10 terminators and 2046 replays.
		for steps in [37873, 37874] {
			let run = InterpreterLimits {
				steps,
				..InterpreterLimits::default()
			};
			for result in [
				direct::run(entry, &mut NoEffects, &inputs, run),
				direct::run_prepared(entry, &dispatch, &mut NoEffects, &inputs, run),
			] {
				let e = result.err().or_fail()?;
				verify_true!(matches!(
					(steps, &e.cause),
					(37873, RuntimeCause::StepLimit)
						| (37874, RuntimeCause::Value(ValueError::DivisionByZero))
				))
				.with_failure_message(|| format!("{e:?}"))?;
				verify_eq!((e.completed_measurements, e.completed_resets), (0, 0))?;
				verify_eq!(e.context.len(), 12)?;
				let trace = e
					.context
					.iter()
					.map(|c| c.block.index())
					.collect::<Vec<_>>();
				verify_eq!(
					blocks.get_or_insert_with(|| trace.clone()).as_slice(),
					trace.as_slice()
				)?;
				let span = e.span.or_fail()?;
				let (owner, id) = source.source_origin(span.source()).or_fail()?;
				verify_eq!(span.range().start, text.find("1.0 /").or_fail()?)?;
				verify_eq!(
					source
						.files(owner.or_fail()?)
						.or_fail()?
						.sources()
						.get(id)
						.or_fail()?
						.text(),
					text
				)?;
			}
		}
	}
	reject_moved_location(bytes)
}

fn reject_moved_location(mut bytes: Vec<u8>) -> Result<()> {
	let read = |bytes: &[u8]| load(bytes, CompileLimits::default(), MatrixPolicy::default(), 0);
	let mut missing = bytes.clone();
	let start = missing.windows(6).position(|s| s == b"(1.0 /").or_fail()?;
	let word = missing
		.windows(8)
		.enumerate()
		.skip(start)
		.find_map(|(i, s)| (s == u64::MAX.to_le_bytes()).then_some(i))
		.or_fail()?;
	*missing.get_mut(word).or_fail()? = 254;
	verify_eq!(
		read(&missing).err().or_fail()?.kind,
		crate::semantic::ErrorKind::InvalidIr
	)?;
	// Move the fault's starting byte into the middle of a UTF-8 character
	// without changing any length or invalidating the containing source.
	let i = bytes.windows(6).position(|s| s == b"(1.0 /").or_fail()?;
	bytes
		.get_mut(i..)
		.or_fail()?
		.get_mut(..2)
		.or_fail()?
		.copy_from_slice("é".as_bytes());
	verify_eq!(
		read(&bytes).err().or_fail()?.kind,
		crate::semantic::ErrorKind::InvalidIr
	)
}

// Substitute a different, individually valid published table. The source,
// imports, current execution and all other records remain intact.
fn changed_original(
	source: &Invocation,
	change: impl FnOnce(&mut crate::ssa::RoutineProgram) -> Result<()>,
) -> Result<Vec<u8>> {
	use crate::ssa::{VerifiedRoutineProgram, storage::Writer};
	let limits = CompileLimits::default();
	let emit = |program: &VerifiedRoutineProgram| -> Result<Vec<u8>> {
		let mut w = Writer::buffer(limits, 0)?;
		w.program(program)?;
		Ok(w.finish())
	};
	let verified = source.verified();
	let (mut bytes, _) = encode(source, verified, limits)?;
	let mut table = verified.program().clone();
	change(&mut table)?;
	let old = emit(verified)?;
	let new = emit(&table.verify_with_captures(verified.captures().clone(), limits)?)?;
	let offset = bytes.windows(old.len()).position(|w| w == old).or_fail()?;
	bytes.splice(offset..offset.checked_add(old.len()).or_fail()?, new);
	Ok(bytes)
}

mod limits;

#[gtest]
fn a_rust_location_without_text_stays_with_its_import_after_relinking() -> Result<()> {
	use crate::{
		SourceMap,
		semantic::{
			stored::tests::NoEffects,
			template::{Files, MacroLocation},
		},
	};
	let limits = CompileLimits::default();
	let text = include_str!("../../../vm/reference/corpus/runner/shared.qasm");
	let (source, files) = template(text)?;
	let call = |p: &crate::ssa::VerifiedRoutineProgram| -> Result<_> {
		direct::run(
			p.runnable().or_fail()?,
			&mut NoEffects,
			&RunInputs::default(),
			InterpreterLimits::default(),
		)
		.err()
		.or_fail()?
		.span
		.or_fail()
	};
	let library = source.invoke(&Captures::default(), &[], &files)?;
	let span = *call(library.verified())?;
	let caller = "routine child(t)[1] = capture_0; qubit q; child(0.0) q;";
	for coordinates in [true, false] {
		let location = MacroLocation {
			span,
			file: "source.rs".into(),
			line: 41,
			column: 12,
		};
		let (empty, _) = Files::new(
			SourceMap::default(),
			coordinates.then_some(location).into_iter().collect(),
			limits,
		)?;
		let def = source.invoke(&Captures::default(), &[], &empty)?;
		let mut input = checked(caller, vec![extract(&def, 1)?])?;
		for _ in 0..2 {
			let (data, _) = encode(&input, input.verified(), limits)?;
			let (loaded, current, _) =
				load(&data, limits, MatrixPolicy::default(), 0)?.into_parts();
			let fault = call(&current)?;
			let (owner, id) = loaded.source_origin(fault.source()).or_fail()?;
			verify_eq!((id, fault.range()), (span.source(), span.range()))?;
			verify_eq!(loaded.sources().get(id).or_fail()?.text(), caller)?;
			let original = loaded.files(owner.or_fail()?);
			if coordinates {
				let original = original.or_fail()?;
				verify_true!(original.sources().get(id).is_none())?;
				let [loc] = original.locations() else {
					return fail!("missing coordinates");
				};
				verify_eq!(loc.span, span)?;
				verify_eq!(
					(loc.file.as_str(), loc.line, loc.column),
					("source.rs", 41, 12)
				)?;
			} else {
				verify_true!(original.is_none())?;
			}
			input = checked(
				caller,
				vec![loaded.routine::<Unitary>(*loaded.declarations().first().or_fail()?)?],
			)?;
		}
	}
	Ok(())
}
