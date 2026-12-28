use super::*;
use crate::semantic::{
	builder::{ArrayRef, Builder, Int, ValueParameter, imports::ProcedureImports as _},
	declarations::{self, Declaration},
	stored::{FileOrdinals, FilePool, Form, read_syntax, write_syntax},
};
use crate::{
	classical::{ScalarValue, Width},
	ssa::storage::{Reader, Writer},
	vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
};

fn original(builder: Builder, bank: &Captures) -> Result<Vec<u8>> {
	let limits = CompileLimits::default();
	let (module, _) = builder.finish_structured(bank, &[], limits)?;
	let (files, _) = Files::new(SourceMap::default(), Vec::new(), limits)?;
	let mut writer = Writer::buffer(limits, 0)?;
	FileOrdinals::default().write(&mut writer, &files)?;
	write_syntax(&mut writer, &module)?;
	Ok(writer.finish())
}

fn restore(
	bytes: &[u8],
	bank: &Captures,
	imports: &[Declaration],
) -> Result<crate::routine::link::Linked> {
	let limits = CompileLimits::default();
	verify_true!(load(bytes, limits).is_err())?;
	let mut reader = Reader::new(bytes, limits)?;
	let files = FilePool::default().read(&mut reader)?;
	let (module, _) = read_syntax(&mut reader, &files, Form::Structured)?;
	let limits = reader.finish()?;
	Ok(declarations::structured(
		&module,
		bank,
		imports,
		files.reserved(),
		limits,
	)?)
}

#[gtest]
fn imported_mutable_row_and_last_return_observe_all_three_iterations() -> Result<()> {
	let signature = (
		ArrayRef::<Int<64>, 2>::mutable(),
		ValueParameter::<Int<64>>::new(),
	);
	let mut library = Builder::new()?;
	library.define_subroutine("add", signature.clone(), |body, (row, delta)| {
		let index = body.integer::<64>(0)?;
		let updated = body.array_read(&row, &index)?.add(&delta)?;
		body.array_write(&row, &index, &updated)?;
		body.array_read(&row, &index)
	})?;
	let bank = Captures::default();
	let (_, source) = library.finish_structured(&bank, &[], CompileLimits::default())?;
	let handle = source
		.routine::<crate::Effectful>(source.verified().program().routine_id(1))?
		.repeat(3)?;
	let mut caller = Builder::new()?;
	let add = caller.import_subroutine::<_, Int<64>>("update", signature, handle.clone())?;
	let row = caller.array("row", &[caller.integer::<64>(1)?, caller.integer(9)?])?;
	let last = caller.call_subroutine(&add, (row.clone(), caller.integer(2)?))?;
	caller.output("result", &last)?;
	caller.output(
		"after",
		&caller.array_read(&row, &caller.integer::<64>(0)?)?,
	)?;
	let bytes = original(caller, &bank)?;
	let checked = restore(&bytes, &bank, &[Declaration::Procedure(handle)])?;
	let runnable = checked.verified().runnable().or_fail()?;
	let answer = ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 7)?);
	let output = direct::run(
		runnable,
		&mut NoEffects,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(output.outputs.get("after"), Some(&answer))?;
	verify_eq!(output.outputs.get("result"), Some(&answer))
}

use crate::{
	GateKind,
	semantic::{builder::imports::GateImports as _, finite::FiniteOperation as F},
	ssa::RepeatCount,
	vm::{GateRequest, QuantumBackend, QuantumControl},
};

#[derive(Debug, PartialEq, Eq)]
enum Event {
	Gate(GateKind, Vec<usize>, Vec<QuantumControl>, bool, Vec<u64>),
	Measure(usize),
	Reset(usize),
	Barrier(Vec<usize>),
}

#[derive(Default)]
struct Feedback(Vec<Event>);

impl QuantumBackend for Feedback {
	type Error = std::io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::io::Result<()> {
		self.0.push(Event::Gate(
			request.gate,
			request.targets.to_vec(),
			request.controls.to_vec(),
			request.inverse,
			request.parameters.iter().map(|p| p.to_bits()).collect(),
		));
		Ok(())
	}
	fn measure(&mut self, q: usize) -> std::io::Result<bool> {
		self.0.push(Event::Measure(q));
		Ok(true)
	}
	fn barrier(&mut self, q: &[usize]) -> std::io::Result<()> {
		self.0.push(Event::Barrier(q.to_vec()));
		Ok(())
	}
	fn reset(&mut self, q: usize) -> std::io::Result<()> {
		self.0.push(Event::Reset(q));
		Ok(())
	}
}

fn feedback(count: usize, child: &Routine<Unitary>, bank: &Captures) -> Result<Vec<u8>> {
	let mut b = Builder::new()?;
	b.import_gate("turn", child.clone())?;
	let wires = [b.qubit("observe", 1)?, b.qubit("a", 1)?, b.qubit("b", 1)?];
	let bit = b.output("measured", &b.bitstring::<1>("0")?)?;
	b.append_finite_fragment(
		vec![
			F::Gate {
				gate: GateKind::X,
				arguments: vec![],
				targets: vec![0],
				controls: vec![],
			},
			F::Measure { qubit: 0, bit: 0 },
			F::Conditional {
				bit: 0,
				expected: true,
				operation: Box::new(F::Call {
					declaration: 0,
					targets: vec![2],
					controls: vec![(1, false)],
					arguments: vec![0],
					adjoint: true,
					repeat: RepeatCount::ONE.checked_mul(count)?,
				}),
			},
			F::Barrier(vec![2, 1]),
			F::Reset(0),
		],
		&wires,
		&[bit],
	)?;
	original(b, bank)
}

#[gtest]
fn finite_feedback_keeps_the_adjoint_sign_and_count_without_expanding_it() -> Result<()> {
	use crate::{Angle, classical::FloatWidth, quantum::Gate};
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let angle = Angle::parameter(body.parameter("theta")?)?;
	body.gate(Gate::Rz(angle), &[body.qubit(0)?], &[])?;
	let child = Routine::<Unitary>::from_region(&body.finish()?, CompileLimits::default())?;
	let bank = Captures {
		scalars: [ScalarValue::floating(FloatWidth::F64, -0.0)?].into(),
		..Captures::default()
	};
	let once = feedback(1, &child, &bank)?;
	let large = feedback(1_000_000, &child, &bank)?;
	verify_eq!(once.len(), large.len())?;
	let imports = [Declaration::Gate(child.into())];
	let checked = restore(&once, &bank, &imports)?;
	let mut actual = Feedback::default();
	let limits = InterpreterLimits::default();
	let output = direct::run(
		checked.verified().runnable().or_fail()?,
		&mut actual,
		&RunInputs::default(),
		limits,
	)?;
	verify_eq!(output.completed_measurements, 1)?;
	verify_eq!(output.completed_resets, 1)?;
	verify_eq!(
		output.outputs.get("measured"),
		Some(&ClassicalValue::Scalar(ScalarValue::bitstring("1")?))
	)?;
	verify_eq!(
		actual.0,
		vec![
			Event::Gate(GateKind::X, vec![0], vec![], false, vec![]),
			Event::Measure(0),
			Event::Gate(
				GateKind::Rz,
				vec![2],
				vec![QuantumControl {
					qubit: 1,
					positive: false
				}],
				true,
				vec![(-0_f64).to_bits()]
			),
			Event::Barrier(vec![2, 1]),
			Event::Reset(0),
		]
	)?;
	let entry = checked.verified().runnable().or_fail()?;
	let prepared = direct::prepared::prepare_dispatch(entry, limits)?;
	let mut replay = Feedback::default();
	verify_eq!(
		direct::run_prepared(entry, &prepared, &mut replay, &RunInputs::default(), limits)?,
		output
	)?;
	verify_eq!(replay.0, actual.0)?;
	let checked = restore(&large, &bank, &imports)?;
	let limited = InterpreterLimits {
		steps: output.steps,
		..limits
	};
	let error = direct::run(
		checked.verified().runnable().or_fail()?,
		&mut Feedback::default(),
		&RunInputs::default(),
		limited,
	)
	.err()
	.or_fail()?;
	verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StepLimit))
}
