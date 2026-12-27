//! Structured declarations through caller resolution and direct execution.
use super::{
	ArrayRef, Builder, CompileLimits, Int, ValueParameter,
	imports::{GateImports as _, ProcedureImports as _},
};
use crate::{
	Effectful, Routine,
	classical::{ScalarValue, Width},
	routine::link::Linked,
	ssa::Captures,
	vm::{ClassicalValue, GateRequest, InterpreterLimits, QuantumBackend, RunInputs, direct},
};
use googletest::prelude::*;
use std::io;

#[derive(Debug, PartialEq)]
struct Rotation {
	target: usize,
	angle: f64,
	controls: Vec<crate::vm::QuantumControl>,
	adjoint: bool,
}
#[derive(Default)]
struct Observer {
	rotations: Vec<Rotation>,
	resets: Vec<usize>,
}

impl QuantumBackend for Observer {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		let (crate::GateKind::Rz, [target], [angle]) =
			(request.gate, request.targets, request.parameters)
		else {
			return Err(io::Error::other("unexpected gate"));
		};
		self.rotations.push(Rotation {
			target: *target,
			angle: *angle,
			controls: request.controls.to_vec(),
			adjoint: request.inverse,
		});
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
	fn reset(&mut self, wire: usize) -> io::Result<()> {
		self.resets.push(wire);
		Ok(())
	}
}

fn link(builder: Builder) -> Result<Linked> {
	Ok(builder
		.finish_structured(&Captures::default(), &[], CompileLimits::default())?
		.1)
}

fn int(value: i128) -> Result<ClassicalValue> {
	Ok(ClassicalValue::Scalar(ScalarValue::signed(
		Width::new(64)?,
		value,
	)?))
}

fn bump() -> Result<Routine<Effectful>> {
	let mut b = Builder::new()?;
	let signature = (
		ArrayRef::<Int<64>, 2>::mutable(),
		ValueParameter::<Int<64>>::new(),
	);
	b.define_subroutine("bump", signature, |body, (row, delta)| {
		let first = body.integer::<64>(0)?;
		let value = body.array_read(&row, &first)?.add(&delta)?;
		body.array_write(&row, &first, &value)?;
		body.array_read(&row, &first)
	})?;
	let library = link(b)?;
	let id = library.verified().program().routine_id(1);
	Ok(library.routine(id)?)
}

#[gtest]
fn nested_import_writes_through_and_returns_the_last_invocation() -> Result<()> {
	let mut b = Builder::new()?;
	let signature = (
		ArrayRef::<Int<64>, 2>::mutable(),
		ValueParameter::<Int<64>>::new(),
	);
	let bump =
		b.import_subroutine::<_, Int<64>>("advance", signature.clone(), bump()?.repeat(3)?)?;
	let wrap = b.define_subroutine("wrap", signature, |body, arguments| {
		body.call_subroutine(&bump, arguments)
	})?;
	let row = b.array("row", &[b.integer::<64>(1)?, b.integer(9)?])?;
	let last = b.call_subroutine(&wrap, (row.clone(), b.integer(2)?))?;
	b.output("last", &last)?;
	b.output("after", &b.array_read(&row, &b.integer::<64>(0)?)?)?;
	let caller = link(b)?;
	let output = direct::run(
		caller.verified().runnable().or_fail()?,
		&mut Observer::default(),
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(output.outputs.get("last"), Some(&int(7)?))?;
	verify_eq!(output.outputs.get("after"), Some(&int(7)?))
}

#[gtest]
fn rejected_signatures_do_not_publish_an_unused_import() -> Result<()> {
	use super::{ErrorKind, Uint};
	let target = bump()?;
	let mut b = Builder::new()?;
	let mutable = ArrayRef::<Int<64>, 2>::mutable();
	let scalar = ValueParameter::<Int<64>>::new();
	let valid = (mutable.clone(), scalar.clone());
	for error in [
		b.import_subroutine::<_, Int<64>>(
			"wrong",
			(ArrayRef::<Int<64>, 2>::readonly(), scalar.clone()),
			target.clone(),
		)
		.err(),
		b.import_subroutine::<_, Int<64>>(
			"wrong",
			(ArrayRef::<Int<64>, 3>::mutable(), scalar.clone()),
			target.clone(),
		)
		.err(),
		b.import_subroutine::<_, Int<64>>(
			"wrong",
			(ArrayRef::<Int<32>, 2>::mutable(), scalar.clone()),
			target.clone(),
		)
		.err(),
		b.import_subroutine::<_, Int<64>>(
			"wrong",
			(mutable.clone(), ValueParameter::<Uint<64>>::new()),
			target.clone(),
		)
		.err(),
		b.import_subroutine::<_, Int<64>>(
			"wrong",
			(mutable.clone(), ValueParameter::<Int<32>>::new()),
			target.clone(),
		)
		.err(),
		b.import_subroutine::<_, Int<64>>("wrong", (scalar, mutable), target.clone())
			.err(),
		b.import_subroutine::<_, Int<64>>("wrong", (), target.clone())
			.err(),
		b.import_subroutine::<_, Int<32>>("wrong", valid.clone(), target.clone())
			.err(),
		b.import_subroutine::<_, Uint<64>>("wrong", valid.clone(), target.clone())
			.err(),
	] {
		verify_eq!(error.or_fail()?.kind, ErrorKind::Type)?;
	}
	verify_eq!(target.repeat(0).err().or_fail()?.kind, ErrorKind::Type)?;
	let definition = b.import_subroutine::<_, Int<64>>("valid", valid, target)?;
	let mut foreign = Builder::new()?;
	let row = foreign.array("row", &[foreign.integer::<64>(0)?, foreign.integer(1)?])?;
	verify_eq!(
		foreign
			.call_subroutine(&definition, (row, foreign.integer(2)?))
			.err()
			.or_fail()?
			.kind,
		ErrorKind::InvalidIr
	)?;
	link(b)?;
	Ok(())
}

#[gtest]
fn unused_external_declarations_are_checked_against_the_actual_procedure() -> Result<()> {
	use crate::{
		semantic::{
			ErrorKind,
			declarations::{self, Declaration},
		},
		syntax::{StatementKind, Type},
	};
	let handle = bump()?;
	let mut b = Builder::new()?;
	let signature = (
		ArrayRef::<Int<64>, 2>::mutable(),
		ValueParameter::<Int<64>>::new(),
	);
	b.import_subroutine::<_, Int<64>>("advance", signature, handle.clone())?;
	let limits = CompileLimits::default();
	let values = Captures::default();
	let (original, _) = b.finish_structured(&values, &[], limits)?;
	let bank = [Declaration::Procedure(handle)];
	let admit = |source: &crate::syntax::Module| {
		declarations::structured(source, &values, &bank, &[], limits)
	};
	admit(&original)?;
	for defect in 0..4 {
		let mut edited = original.clone();
		let StatementKind::ProcedureImport {
			parameters, result, ..
		} = &mut edited.statements.first_mut().or_fail()?.kind
		else {
			return fail!("expected a procedure declaration");
		};
		let row = parameters.first_mut().or_fail()?;
		let Type::Array { reference, .. } = &mut row.ty else {
			return fail!("expected an array parameter");
		};
		match defect {
			0 => *reference = false,
			1 => row.mutable = false,
			2 => *result = None,
			_ => parameters.reverse(),
		}
		verify_eq!(admit(&edited).err().or_fail()?.kind, ErrorKind::Type)?;
	}
	verify_eq!(
		declarations::Unresolved::admit(original.clone(), limits)
			.err()
			.or_fail()?
			.kind,
		ErrorKind::Capability
	)?;
	admit(&original)?;
	Ok(())
}

fn check_array(
	rows: usize,
	cols: usize,
	axis: usize,
	defect: usize,
	original: i128,
	repeats: usize,
) -> Result<()> {
	use super::{ErrorKind, RankedArrayRef};
	let shape = [rows, cols];
	let mut wrong = shape;
	let dimension = wrong.get_mut(axis).or_fail()?;
	*dimension = dimension.checked_add(1).or_fail()?;
	let reference = RankedArrayRef::<Int<64>, 2>::mutable(shape);
	let mut lib = Builder::new()?;
	lib.define_array_subroutine("step", reference.clone(), shape, |b, values| {
		let index = [b.integer::<64>(0)?, b.integer(0)?];
		let next = b.ranked_read(&values, &index)?.add(&b.integer(2)?)?;
		b.ranked_write(&values, &index, &next)?;
		Ok(values)
	})?;
	let lib = link(lib)?;
	let step = lib
		.routine::<Effectful>(lib.verified().program().routine_id(1))?
		.repeat(repeats)?;
	let mut b = Builder::new()?;
	let (argument, result) = if defect == 0 {
		(wrong, shape)
	} else {
		(shape, wrong)
	};
	let rejected = b.import_array_subroutine::<_, Int<64>, 2>(
		"wrong",
		RankedArrayRef::<Int<64>, 2>::mutable(argument),
		result,
		step.clone(),
	);
	verify_eq!(rejected.err().or_fail()?.kind, ErrorKind::Type)?;
	let imported = b.import_array_subroutine::<_, Int<64>, 2>("step", reference, shape, step)?;
	let values = b.ranked_array(
		"values",
		shape,
		&vec![b.integer::<64>(original)?; rows.checked_mul(cols).or_fail()?],
	)?;
	let last = b.call_array_subroutine(&imported, values.clone())?;
	b.output_array("result", &last)?;
	b.output_array("after", &values)?;
	let caller = link(b)?;
	let output = direct::run(
		caller.verified().runnable().or_fail()?,
		&mut Observer::default(),
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	let mut result = vec![vec![int(original)?; cols]; rows];
	let delta = i128::try_from(repeats)?.checked_mul(2).or_fail()?;
	*result.first_mut().or_fail()?.first_mut().or_fail()? =
		int(original.checked_add(delta).or_fail()?)?;
	let expected = ClassicalValue::Array(result.into_iter().map(ClassicalValue::Array).collect());
	verify_eq!(output.outputs.get("result"), Some(&expected))?;
	verify_eq!(output.outputs.get("after"), Some(&expected))
}

#[gtest]
fn array_imports_check_every_dimension_and_return_the_final_array_by_value() -> Result<()> {
	use proptest::test_runner::{TestCaseError, TestRunner};
	let cases = (
		1_usize..=3,
		1_usize..=4,
		0_usize..=1,
		0_usize..=1,
		0_i128..=255,
		1_usize..=5,
	);
	TestRunner::deterministic().run(&cases, |(rows, cols, axis, defect, original, repeats)| {
		check_array(rows, cols, axis, defect, original, repeats)
			.map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn repeated_register_procedure_preserves_width_and_checks_zero_count_operands() -> Result<()> {
	use super::{ErrorKind, QubitArrayParameter, QubitParameter};
	use crate::{classical::ValueError, vm::RuntimeCause};
	let mut lib = Builder::new()?;
	let args = (
		QubitArrayParameter::<2>,
		(QubitParameter, (QubitParameter, QubitParameter)),
	);
	lib.define_procedure("clear", args, |body, (reg, (a, (b, c)))| {
		body.reset(&reg)?;
		body.reset(&a)?;
		body.reset(&b)?;
		body.reset(&c)
	})?;
	let lib = link(lib)?;
	let handle = lib.routine::<Effectful>(lib.verified().program().routine_id(1))?;
	let mut b = Builder::new()?;
	let wrong = (
		QubitArrayParameter::<3>,
		(QubitParameter, (QubitParameter, QubitParameter)),
	);
	verify_eq!(
		b.import_procedure("bad", wrong, handle.clone())
			.err()
			.or_fail()?
			.kind,
		ErrorKind::Type
	)?;
	verify_eq!(
		b.import_subroutine::<_, Int<64>>("bad", args, handle.clone())
			.err()
			.or_fail()?
			.kind,
		ErrorKind::Type
	)?;
	let skip = b.import_procedure("skip", args, handle.repeat(0)?)?;
	let clear = b.import_procedure("clear", args, handle.repeat(2)?)?;
	let input = b.input::<Int<64>>("i")?;
	let last = b.input::<Int<64>>("j")?;
	let q = b.qubit("q", 3)?;
	let reg = b.qubit("reg", 2)?;
	let first = b.index(&q, &b.integer::<64>(0)?)?;
	let second = b.index(&q, &b.read(&input)?)?;
	let third = b.index(&q, &b.read(&last)?)?;
	b.call_procedure(&skip, (reg.clone(), (first.clone(), (second, third))))?;
	let one = b.index(&q, &b.integer::<64>(1)?)?;
	let two = b.index(&q, &b.integer::<64>(2)?)?;
	b.call_procedure(&clear, (reg, (first, (one, two))))?;
	let caller = link(b)?;
	let runnable = caller.verified().runnable().or_fail()?;
	for (i, j) in [(0, 3), (0, 2), (1, 2)] {
		let mut inputs = RunInputs::default();
		inputs.insert("i", int(i)?)?;
		inputs.insert("j", int(j)?)?;
		let mut obs = Observer::default();
		let output = direct::run(runnable, &mut obs, &inputs, InterpreterLimits::default());
		if i == 0 {
			let error = output.err().or_fail()?;
			if j == 3 {
				verify_true!(matches!(
					error.cause,
					RuntimeCause::Value(ValueError::Index {
						index: 3,
						length: 3
					})
				))?;
			} else {
				verify_true!(matches!(error.cause, RuntimeCause::Alias))?;
			}
			verify_eq!(error.completed_resets, 0)?;
			verify_that!(obs.resets, is_empty())?;
		} else {
			output?;
			verify_eq!(obs.resets, vec![3, 4, 0, 1, 2, 3, 4, 0, 1, 2])?;
		}
	}
	Ok(())
}

#[gtest]
fn mixed_declarations_preserve_weakened_order_direction_and_trailing_controls() -> Result<()> {
	use super::{ErrorKind, Float, QubitParameter};
	use crate::{
		GateKind, Unitary,
		quantum::ControlState::{One, Zero},
		vm::QuantumControl,
	};
	let limits = CompileLimits::default();
	let mut lib = Builder::new()?;
	lib.define_gate("turn", 1, 1, |body, parameters, wires| {
		body.gate(GateKind::Rz, parameters, wires)
	})?;
	let lib = link(lib)?;
	let mut candidate = lib.verified().program().clone();
	let row = candidate
		.routines
		.iter_mut()
		.find(|row| row.name.starts_with("turn"))
		.or_fail()?;
	row.parameters.reverse();
	let id = row.id;
	let owner = candidate.verify(limits)?;
	let turn = Routine::<Unitary>::from_verified(&owner, id)?;
	let weakened: Routine<Effectful> = turn
		.controlled(&[Zero, One], limits)?
		.adjoint()
		.repeat(2)?
		.into();
	let mut b = Builder::new()?;
	let wire = QubitParameter;
	let angle = ValueParameter::<Float<64>>::new();
	let mixed = (wire, (angle.clone(), (wire, wire)));
	let sorted = (angle, (wire, (wire, wire)));
	verify_eq!(
		b.import_procedure("wrong", sorted, weakened.clone())
			.err()
			.or_fail()?
			.kind,
		ErrorKind::Type
	)?;
	let step = b.import_procedure("step", mixed, weakened)?;
	let pulse = b.define_gate("pulse", 1, 1, |body, angles, wires| {
		body.gate(GateKind::Rz, angles, wires)
	})?;
	let gate = b.import_gate("gate", turn)?;
	let local = b.define_procedure("apply", (wire, (wire, wire)), |body, (a, (c, d))| {
		body.call_gate(
			&pulse,
			&[body.floating::<64>(0.125)?],
			std::slice::from_ref(&a),
			&[],
		)?;
		body.call_procedure(&step, (a, (body.floating(0.25)?, (c.clone(), d))))?;
		body.call_gate(&gate, &[body.floating(0.5)?], &[c], &[])
	})?;
	let operands = (b.qubit("a", 1)?, (b.qubit("c", 1)?, b.qubit("d", 1)?));
	b.call_procedure(&local, operands)?;
	let caller = link(b)?;
	let mut obs = Observer::default();
	direct::run(
		caller.verified().runnable().or_fail()?,
		&mut obs,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	let controlled = || Rotation {
		target: 0,
		angle: 0.25,
		controls: vec![
			QuantumControl {
				qubit: 1,
				positive: false,
			},
			QuantumControl {
				qubit: 2,
				positive: true,
			},
		],
		adjoint: true,
	};
	verify_eq!(
		obs.rotations,
		vec![
			Rotation {
				target: 0,
				angle: 0.125,
				controls: vec![],
				adjoint: false
			},
			controlled(),
			controlled(),
			Rotation {
				target: 1,
				angle: 0.5,
				controls: vec![],
				adjoint: false
			}
		]
	)
}

#[gtest]
fn an_external_array_result_cannot_change_to_a_reference() -> Result<()> {
	use super::{ErrorKind, RankedArrayRef};
	use crate::{
		semantic::declarations::{Declaration, structured},
		syntax::{StatementKind, Type},
	};
	let limits = CompileLimits::default();
	let mut lib = Builder::new()?;
	let shape = [2, 3];
	let sig = RankedArrayRef::<Int<64>, 2>::readonly(shape);
	lib.define_array_subroutine("copy", sig.clone(), shape, |_, a| Ok(a))?;
	let lib = link(lib)?;
	let copy = lib.routine::<Effectful>(lib.verified().program().routine_id(1))?;
	let mut b = Builder::new()?;
	b.import_array_subroutine::<_, Int<64>, 2>("copy", sig, shape, copy.clone())?;
	let values = Captures::default();
	let (mut syntax, _) = b.finish_structured(&values, &[], limits)?;
	let StatementKind::ProcedureImport {
		result: Some(Type::Array { reference, .. }),
		..
	} = &mut syntax.statements.first_mut().or_fail()?.kind
	else {
		return fail!("missing array result");
	};
	*reference = true;
	let bad = structured(
		&syntax,
		&values,
		&[Declaration::Procedure(copy)],
		&[],
		limits,
	);
	verify_eq!(bad.err().or_fail()?.kind, ErrorKind::Type)
}

#[gtest]
fn unused_qubit_declarations_must_be_exclusive() -> Result<()> {
	use super::{ErrorKind, QubitParameter};
	use crate::{
		semantic::declarations::{Declaration, structured},
		syntax::StatementKind,
	};
	let limits = CompileLimits::default();
	let mut lib = Builder::new()?;
	lib.define_procedure("clear", QubitParameter, |b, q| b.reset(&q))?;
	let lib = link(lib)?;
	let clear = lib.routine::<Effectful>(lib.verified().program().routine_id(1))?;
	let mut b = Builder::new()?;
	b.import_procedure("clear", QubitParameter, clear.clone())?;
	let values = Captures::default();
	let (mut syntax, _) = b.finish_structured(&values, &[], limits)?;
	let StatementKind::ProcedureImport { parameters, .. } =
		&mut syntax.statements.first_mut().or_fail()?.kind
	else {
		return fail!("missing qubit parameter");
	};
	parameters.first_mut().or_fail()?.mutable = false;
	let bad = structured(
		&syntax,
		&values,
		&[Declaration::Procedure(clear)],
		&[],
		limits,
	);
	verify_eq!(bad.err().or_fail()?.kind, ErrorKind::Type)
}

#[gtest]
fn procedure_declarations_respect_slot_and_storage_limits() -> Result<()> {
	use super::ErrorKind;
	let handle = bump()?;
	let signature = (
		ArrayRef::<Int<64>, 2>::mutable(),
		ValueParameter::<Int<64>>::new(),
	);
	let make = |slots| {
		Builder::with_limits(CompileLimits {
			slots,
			..CompileLimits::default()
		})
	};
	let mut short = make(1)?;
	verify_eq!(
		short
			.import_subroutine::<_, Int<64>>("too_many", signature.clone(), handle.clone())
			.err()
			.or_fail()?
			.kind,
		ErrorKind::Resource
	)?;
	link(short)?;
	let compile = |bytes, count| -> std::result::Result<_, super::SemanticError> {
		let mut b = make(2)?;
		let advance =
			b.import_subroutine::<_, Int<64>>("advance", signature.clone(), handle.repeat(count)?)?;
		let row = b.array("row", &[b.integer::<64>(0)?, b.integer(1)?])?;
		b.output("last", &b.call_subroutine(&advance, (row, b.integer(1)?))?)?;
		let limits = CompileLimits {
			storage_bytes: bytes,
			..CompileLimits::default()
		};
		b.finish_structured(&Captures::default(), &[], limits)
	};
	let mut short = 0;
	let mut fits = CompileLimits::default().storage_bytes;
	while fits.abs_diff(short) > 1 {
		let probe = usize::midpoint(short, fits);
		match compile(probe, 1) {
			Ok(_) => fits = probe,
			Err(e) => {
				verify_eq!(e.kind, ErrorKind::Resource)?;
				short = probe;
			}
		}
	}
	for count in [1, 1_000_000] {
		verify_eq!(
			compile(short, count).err().or_fail()?.kind,
			ErrorKind::Resource
		)?;
		compile(fits, count)?;
	}
	Ok(())
}

#[gtest]
fn an_imported_failure_retains_source_and_completed_resets_in_order() -> Result<()> {
	use super::QubitParameter;
	use crate::{
		SourceId, SourceSnapshot, classical::ValueError, semantic, syntax, vm::RuntimeCause,
	};
	let limits = CompileLimits::default();
	let text = "def divide(qubit q, int n) -> int { reset q; return 12 / n; }";
	let source_id = SourceId::new(11);
	let module = syntax::parse_source(&SourceSnapshot::new(source_id, "division", text))?;
	let owner = semantic::linked(&module, limits)?;
	let handle = Routine::<Effectful>::from_verified(&owner, owner.program().routine_id(1))?;
	let mut b = Builder::new()?;
	let signature = (QubitParameter, ValueParameter::<Int<64>>::new());
	let divide = b.import_subroutine::<_, Int<64>>("divide", signature.clone(), handle)?;
	let wrap = b.define_subroutine("outer", signature, |body, args| {
		body.call_subroutine(&divide, args)
	})?;
	let q = b.qubit("q", 1)?;
	let n = b.input::<Int<64>>("n")?;
	b.reset(&q)?;
	b.output(
		"answer",
		&b.call_subroutine(&wrap, (q.clone(), b.read(&n)?))?,
	)?;
	b.reset(&q)?;
	let (_, caller) = b.finish_structured(&Captures::default(), &[source_id], limits)?;
	for n in [3, 0, 4] {
		let mut inputs = RunInputs::default();
		inputs.insert("n", int(n)?)?;
		let mut obs = Observer::default();
		let result = direct::run(
			caller.verified().runnable().or_fail()?,
			&mut obs,
			&inputs,
			InterpreterLimits::default(),
		);
		if n == 0 {
			let error = result.err().or_fail()?;
			verify_true!(matches!(
				error.cause,
				RuntimeCause::Value(ValueError::DivisionByZero)
			))?;
			verify_eq!(error.completed_resets, 2)?;
			verify_eq!(error.context.len(), 3)?;
			let span = error.span.or_fail()?;
			verify_eq!(span.range().start, text.find("12 / n").or_fail()?)?;
			verify_ne!(span.source(), source_id)?;
			verify_eq!(
				caller.source_origin(span.source()),
				Some((Some(owner.snapshot()), source_id))
			)?;
		} else {
			verify_eq!(
				result?.outputs.get("answer"),
				Some(&int(12_i128.checked_div(n).or_fail()?)?)
			)?;
			verify_eq!(obs.resets, vec![0, 0, 0])?;
		}
	}
	Ok(())
}

#[gtest]
fn reused_capture_indices_keep_each_owners_bits_and_reject_foreign_ids() -> Result<()> {
	use super::{ErrorKind, Float};
	use crate::classical::FloatWidth;
	let limits = CompileLimits::default();
	let library = |value| -> Result<Linked> {
		let mut b = Builder::new()?;
		b.define_subroutine("read", (), |body, ()| body.capture(0))?;
		let captures = Captures {
			scalars: vec![ScalarValue::floating(FloatWidth::F64, value)?].into(),
			..Captures::default()
		};
		Ok(b.finish_structured(&captures, &[], limits)?.1)
	};
	let first = library(-0.0)?;
	let second = library(0.25)?;
	let source = first.verified().program();
	verify_eq!(
		first
			.routine::<Effectful>(source.entry)
			.err()
			.or_fail()?
			.kind,
		ErrorKind::Type
	)?;
	for id in [
		source.routine_id(2),
		second.verified().program().routine_id(1),
	] {
		verify_eq!(
			first.routine::<Effectful>(id).err().or_fail()?.kind,
			ErrorKind::InvalidIr
		)?;
	}
	let mut b = Builder::new()?;
	for (name, library) in [("first", &first), ("second", &second)] {
		let read = library.routine::<Effectful>(library.verified().program().routine_id(1))?;
		let imported = b.import_subroutine::<_, Float<64>>("read", (), read)?;
		b.output(name, &b.call_subroutine(&imported, ())?)?;
	}
	let link = link(b)?;
	let output = direct::run(
		link.verified().runnable().or_fail()?,
		&mut Observer::default(),
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	for (name, expected) in [("first", -0.0_f64), ("second", 0.25)] {
		let actual = output
			.outputs
			.get(name)
			.and_then(ClassicalValue::as_scalar)
			.or_fail()?
			.to_f64()?;
		verify_eq!(actual.to_bits(), expected.to_bits())?;
	}
	Ok(())
}

#[gtest]
fn an_imported_procedure_is_illegal_even_in_an_unused_gate() -> Result<()> {
	use super::{ErrorKind, QubitParameter};
	let mut lib = Builder::new()?;
	lib.define_procedure("clear", QubitParameter, |b, q| b.reset(&q))?;
	let lib = link(lib)?;
	let clear = lib.routine::<Effectful>(lib.verified().program().routine_id(1))?;
	let mut b = Builder::new()?;
	let imported = b.import_procedure("skip", QubitParameter, clear.repeat(0)?)?;
	b.define_gate("outer", 0, 1, |body, _, wires| {
		let target = wires
			.first()
			.ok_or_else(|| super::SemanticError::invalid("missing gate operand"))?;
		body.call_procedure(&imported, target.clone())
	})?;
	let bad = b.finish_structured(&Captures::default(), &[], CompileLimits::default());
	verify_eq!(bad.err().or_fail()?.kind, ErrorKind::Type)
}
