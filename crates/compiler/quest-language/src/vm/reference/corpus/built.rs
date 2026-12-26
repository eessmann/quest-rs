//! Programs authored with the typed language builder. Each is admitted
//! through the builder, without a conversion to text.
use super::{CompileLimits, inputs};
use crate::{
	GateKind,
	semantic::builder::{
		ArrayRef, Bit, Builder, Int, Modifier, QubitArrayParameter, QubitParameter, RankedArrayRef,
		ValueParameter,
	},
};
use googletest::{Result, prelude::*};

#[gtest]
fn typed_programs_preserve_effects_loops_outputs_and_reference_arguments() -> Result<()> {
	for (name, builder) in [
		("tutorial loop", tutorial_loop()?),
		("hygienic locals", locals()?),
		("shared expression", rotations(0.125, 3, 2)?),
		("typed rotation", rotations(0.25, 0, 1)?),
		("adjoint call", adjoint()?),
		("array function", increment()?),
		("mixed references", update()?),
		("measurement procedure", observe()?),
		("ranked arrays", ranked()?),
		("sum after rejection", shared_sum()?),
		("accepted element", accepted_element()?),
	] {
		let program = crate::vm::reference::comparison(builder.finish(CompileLimits::default())?)?;
		inputs::exercise(name, &program).with_failure_message(|| name.to_string())?;
	}
	Ok(())
}

fn tutorial_loop() -> Result<Builder> {
	let mut b = Builder::new()?;
	let count = b.local("counter", &b.integer::<32>(0)?)?;
	let q = b.qubit("q", 1)?;
	let condition = b.read(&count)?.less(&b.integer(3)?)?;
	b.while_loop(&condition, |body| {
		body.gate(GateKind::X, &[], &[q])?;
		body.assign(&count, &body.read(&count)?.add(&body.integer(1)?)?)
	})?;
	Ok(b)
}

fn locals() -> Result<Builder> {
	let mut b = Builder::new()?;
	let zero = b.integer::<32>(0)?;
	let slot = b.local("value", &zero)?;
	b.if_else(
		&b.boolean(true)?,
		|body| {
			body.local("value", &body.boolean(false)?)?;
			body.assign(&slot, &zero)
		},
		|_| Ok(()),
	)?;
	Ok(b)
}

fn rotations(start: f64, doublings: usize, count: usize) -> Result<Builder> {
	let mut b = Builder::new()?;
	let q = [b.qubit("q", 1)?];
	let mut angle = b.floating::<64>(start)?;
	for _ in 0..doublings {
		angle = angle.add(&angle)?;
	}
	for _ in 0..count {
		b.gate(GateKind::Rx, std::slice::from_ref(&angle), &q)?;
	}
	Ok(b)
}

fn adjoint() -> Result<Builder> {
	let mut b = Builder::new()?;
	let q = b.qubit("q", 1)?;
	let result = b.output("result", &b.bitstring::<1>("0")?)?;
	let turn = b.define_gate("turn", 1, 1, |body, args, wires| {
		body.gate(GateKind::Rz, args, wires)
	})?;
	b.call_gate(
		&turn,
		&[b.floating(0.2)?],
		std::slice::from_ref(&q),
		&[Modifier::Adjoint],
	)?;
	b.measure(&q, &result)?;
	b.reset(&q)?;
	b.barrier(&[q])?;
	Ok(b)
}

fn increment() -> Result<Builder> {
	let mut b = Builder::new()?;
	let array = b.array("values", &[b.integer::<32>(4)?])?;
	let function =
		b.define_array_function::<Int<32>, Int<32>>("increment", 1, true, |body, data| {
			let first = body.integer::<64>(0)?;
			let next = body.array_read(&data, &first)?.add(&body.integer(1)?)?;
			body.array_write(&data, &first, &next)?;
			Ok(next)
		})?;
	b.output("result", &b.call_array_function(&function, &array)?)?;
	Ok(b)
}

fn update() -> Result<Builder> {
	let mut b = Builder::new()?;
	let scalar = ValueParameter::<Int<64>>::new;
	let update = b.define_subroutine(
		"update",
		(ArrayRef::<Int<64>, 2>::mutable(), (scalar(), scalar())),
		|body, (data, (position, value))| {
			body.array_write(&data, &position, &value)?;
			body.array_read(&data, &position)
		},
	)?;
	let values = b.array("a", &[b.integer(0)?, b.integer(0)?])?;
	let index = b.integer::<64>(1)?;
	let applied = b.call_subroutine(&update, (values.clone(), (index.clone(), b.integer(7)?)))?;
	b.output("result", &applied)?;
	b.output("after", &b.array_read(&values, &index)?)?;
	Ok(b)
}

fn observe() -> Result<Builder> {
	let mut b = Builder::new()?;
	let parameters = (
		QubitParameter,
		(QubitArrayParameter::<2>, ArrayRef::<Bit<1>, 1>::mutable()),
	);
	let procedure = b.define_procedure("observe", parameters, |body, (wire, (pair, bits))| {
		let measured = body.local("measured", &body.bitstring("0")?)?;
		body.measure(&wire, &measured)?;
		body.reset(&pair)?;
		body.array_write(&bits, &body.integer::<64>(0)?, &body.read(&measured)?)
	})?;
	let single = b.qubit("single", 1)?;
	let pair = b.qubit("pair", 2)?;
	let zero = b.integer::<64>(0)?;
	let output = b.array("result", &[b.bitstring("0")?])?;
	b.call_procedure(
		&procedure,
		(b.index(&single, &zero)?, (pair, output.clone())),
	)?;
	b.output("answer", &b.array_read(&output, &zero)?)?;
	Ok(b)
}

fn ranked() -> Result<Builder> {
	type Matrix = RankedArrayRef<Int<64>, 2>;
	let mut b = Builder::new()?;
	let read = Matrix::readonly([2, 2]);
	let copy = b.define_procedure(
		"update",
		(read, Matrix::mutable([2, 2])),
		|body, (from, to)| {
			let zero = body.integer::<64>(0)?;
			let one = body.integer::<64>(1)?;
			let value = body.ranked_read(&from, &[zero.clone(), one.clone()])?;
			body.ranked_write(&to, &[one, zero], &value)
		},
	)?;
	let input = b.input_array::<Int<64>, 2>("values", [2, 2])?;
	let values = vec![b.integer::<64>(0)?; 4];
	let local = b.ranked_array("local", [2, 2], &values)?;
	b.call_procedure(&copy, (input.clone(), local.clone()))?;
	let echo =
		b.define_array_subroutine("echo", Matrix::readonly([2, 2]), [2, 2], |_, array| {
			Ok(array)
		})?;
	let result = b.call_array_subroutine(&echo, input)?;
	b.output_array("original", &result)?;
	b.output_array("changed", &local)?;
	Ok(b)
}

fn shared_sum() -> Result<Builder> {
	let mut b = Builder::with_limits(CompileLimits {
		nodes: 64,
		..CompileLimits::default()
	})?;
	let mut sum = b.integer::<32>(1)?;
	for _ in 0..10 {
		match sum.add(&sum) {
			Ok(next) => sum = next,
			Err(error) => {
				verify_eq!(error.kind, crate::semantic::ErrorKind::Resource)?;
				b.local("sum", &sum)?;
				return Ok(b);
			}
		}
	}
	Err(std::io::Error::other("expected the shared expression to exhaust the node budget").into())
}

fn accepted_element() -> Result<Builder> {
	let mut b = Builder::new()?;
	let mut element = b.integer::<32>(1)?;
	for _ in 0..4 {
		element = element.add(&element)?;
	}
	b.local("accepted", &element)?;
	Ok(b)
}
