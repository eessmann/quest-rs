//! The language-level fixtures declare bank slots. Supply concrete entries
//! for the abstract oracle and payload requests in the original tests.
use super::*;
use crate::{
	GateKind,
	classical::{FloatWidth, ScalarValue, Width},
	semantic::{
		CompileLimits,
		builder::{Builder, Int, Modifier},
		finite::FiniteOperation as F,
	},
	vm::ClassicalValue,
};

fn execute(
	builder: Builder,
	width: usize,
	inputs: &RunInputs,
	captures: &[ScalarValue],
	oracle: usize,
	payload: Option<usize>,
	expected: &Expected,
) -> Result<()> {
	let source = crate::vm::reference::comparison(builder.finish(CompileLimits::default())?)?;
	let oracles = BTreeMap::from([(oracle, single(Gate::H)?)]);
	let mut payloads = BTreeMap::new();
	if let Some(id) = payload {
		payloads.insert(
			id,
			QuantumPayload::Matrix {
				matrix: phased_flip()?,
				control_states: [false].into(),
			},
		);
	}
	let columns = 0..(1usize << width);
	let vectors = columns
		.clone()
		.map(|col| Dense::<false>::from_banks(width, &oracles, &payloads, &[(col, C::ONE)], 0))
		.collect();
	runner::exercise_with(&source, inputs, expected, captures, width, vectors)?;
	let densities = columns
		.map(|col| Dense::<true>::from_banks(width, &oracles, &payloads, &[(col, C::ONE)], 0))
		.collect();
	runner::exercise_with(&source, inputs, expected, captures, width, densities)?;
	Ok(())
}

pub(super) fn compare() -> Result<[&'static str; 4]> {
	let mut b = Builder::new()?;
	let q = b.qubit("q", 1)?;
	let r = b.qubit("r", 1)?;
	b.append_finite_fragment(
		vec![
			F::Gate {
				gate: GateKind::GlobalPhase,
				arguments: vec![4],
				targets: vec![],
				controls: vec![],
			},
			F::Oracle {
				capture: 2,
				targets: vec![1],
				controls: vec![(0, false)],
			},
			F::Payload {
				capture: 3,
				operands: vec![0, 1],
			},
		],
		&[q, r],
		&[],
	)?;
	let values = [ScalarValue::floating(FloatWidth::F64, 0.375)?; 5];
	execute(
		b,
		2,
		&RunInputs::default(),
		&values,
		2,
		Some(3),
		&Expected::Complete,
	)?;

	let mut b = Builder::new()?;
	let oracle = b.oracle("num", 1, 0)?;
	let outer = b.define_gate("wrapper", 0, 1, |b, _, qs| {
		b.call_gate(&oracle, &[], qs, &[])
	})?;
	let q = [b.qubit("q", 1)?];
	for modifier in [Modifier::Adjoint, Modifier::Power(b.integer::<64>(1)?)] {
		b.call_gate(&outer, &[], &q, &[modifier])?;
	}
	execute(
		b,
		1,
		&RunInputs::default(),
		&[],
		0,
		None,
		&Expected::Complete,
	)?;

	let mut b = Builder::new()?;
	let oracle = b.oracle("prior", 1, 3)?;
	let q = [b.qubit("q", 1)?];
	b.call_gate(&oracle, &[], &q, &[])?;
	b.gate(GateKind::Rx, &[b.capture(0)?], &q)?;
	b.gate(GateKind::X, &[], &q)?;
	execute(
		b,
		1,
		&RunInputs::default(),
		&[ScalarValue::floating(FloatWidth::F64, 0.125)?],
		3,
		None,
		&Expected::Complete,
	)?;

	checked_barriers()?;
	Ok([
		"fragment",
		"numerical-adjoint",
		"prior-oracle",
		"payload-barrier",
	])
}

fn checked_barriers() -> Result<()> {
	let mut b = Builder::new()?;
	let oracle = b.oracle("lookup", 1, 3)?;
	let i = b.input::<Int<64>>("i")?;
	let data = b.qubit("data", 3)?;
	let target = b.index(&data, &b.read(&i)?)?;
	let first = b.index(&data, &b.integer::<64>(0)?)?;
	let second = b.index(&data, &b.integer::<64>(1)?)?;
	b.payload(7, &[target.clone(), first.clone()])?;
	b.barrier(&[first.clone(), target.clone()])?;
	b.call_gate(
		&oracle,
		&[],
		&[second, first, target.clone()],
		&[
			Modifier::Control {
				positive: false,
				count: 1,
			},
			Modifier::Control {
				positive: true,
				count: 1,
			},
			Modifier::Adjoint,
			Modifier::Power(b.integer(2)?),
		],
	)?;
	b.barrier(&[])?;
	b.reset(&target)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"i",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, -1)?),
	)?;
	execute(b, 3, &inputs, &[], 3, Some(7), &Expected::Complete)
}
