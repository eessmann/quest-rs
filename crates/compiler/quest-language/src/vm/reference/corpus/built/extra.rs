//! Additional typed programs with explicit classical values and capture banks.
use super::super::runner::{self, Expected};
use super::*;
use crate::{
	classical::{FloatWidth, ScalarValue, ValueError, Width},
	vm::{ClassicalValue, RunInputs},
};
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};

fn captured_rotations() -> Result<()> {
	let mut b = Builder::new()?;
	let q = [b.qubit("q", 2)?];
	let angle = [b.capture(0)?];
	b.gate(GateKind::Rx, &angle, &q)?;
	b.gate(GateKind::Rz, &angle, &q)?;
	let program = crate::vm::reference::comparison(b.finish(CompileLimits::default())?)?;
	let mut generator = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	verify_gt!(generator.config().cases, 0)?;
	generator
		.run(&(-3.0_f64..3.0), |angle| {
			let run = || -> Result<()> {
				for angle in [angle, -angle] {
					let capture = ScalarValue::floating(FloatWidth::F64, angle)?;
					runner::exercise_with(
						&program,
						&RunInputs::default(),
						&Expected::Complete,
						&[capture],
						2,
						runner::starts(2)?,
					)?;
				}
				Ok(())
			};
			run().map_err(|e| proptest::test_runner::TestCaseError::fail(e.to_string()))
		})
		.map_err(|e| std::io::Error::other(e.to_string()))?;
	Ok(())
}

fn deep_array() -> Result<Builder> {
	let mut b = Builder::new()?;
	let a = b.input_array::<Int<64>, 80>("a", [1; 80])?;
	let local = b.copy_array("local", &a)?;
	let zero = b.integer::<64>(0)?;
	let indices = std::array::from_fn(|_| zero.clone());
	b.ranked_write(&local, &indices, &b.integer(7)?)?;
	b.output("answer", &b.ranked_read(&local, &indices)?)?;
	Ok(b)
}

fn dynamic() -> Result<()> {
	let mut b = Builder::new()?;
	let i = b.input::<Int<64>>("i")?;
	let q = b.qubit("q", 2)?;
	let c = b.qubit("c", 1)?;
	let angle = [b.capture(0)?];
	b.gate(GateKind::X, &[], &[b.index(&q, &b.read(&i)?)?])?;
	b.gate(GateKind::GlobalPhase, &angle, &[])?;
	b.gate_with_modifiers(
		GateKind::H,
		&[],
		std::slice::from_ref(&q),
		&[Modifier::Power(b.integer(0)?)],
	)?;
	b.gate_with_modifiers(
		GateKind::Rx,
		&angle,
		&[c, q],
		&[
			Modifier::Power(b.integer(-2)?),
			Modifier::Control {
				positive: false,
				count: 1,
			},
		],
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"i",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, -1)?),
	)?;
	let program = crate::vm::reference::comparison(b.finish(CompileLimits::default())?)?;
	runner::exercise_with(
		&program,
		&inputs,
		&Expected::Complete,
		&[ScalarValue::floating(FloatWidth::F64, -0.)?],
		3,
		runner::starts(3)?,
	)?;
	Ok(())
}

fn sparse_ids() -> Result<()> {
	let mut builder = Builder::new()?;
	let i = builder.input::<Int<64>>("i")?;
	let j = builder.input::<Int<64>>("j")?;
	let q = builder.qubit("q", 2)?;
	let r = builder.qubit("r", 2)?;
	builder.gate(GateKind::X, &[], &[builder.index(&q, &builder.read(&i)?)?])?;
	builder.gate(GateKind::H, &[], &[builder.index(&r, &builder.read(&j)?)?])?;
	let program = crate::vm::reference::comparison(builder.finish(CompileLimits::default())?)?;
	for (left, right) in [(2, 2), (0, 2), (-1, 0)] {
		let mut inputs = RunInputs::default();
		for (key, n) in [("i", left), ("j", right)] {
			inputs.insert(
				key,
				ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, n)?),
			)?;
		}
		let expected = if right == 2 {
			Expected::Value(ValueError::Index {
				index: 2,
				length: 2,
			})
		} else {
			Expected::Complete
		};
		runner::exercise(&program, &inputs, &expected)?;
	}
	Ok(())
}

fn captured_pair() -> Result<()> {
	use crate::{
		SourceId, SourceSnapshot,
		syntax::{ExpressionKind, StatementKind, parse_source},
	};
	let source = SourceSnapshot::new(
		SourceId::new(41),
		"vm",
		"gate pair(a) q { rx(a) q; x q; } qubit[2] q; float theta = 0.25; negctrl @ inv @ pow(2) @ pair(theta) q[0], q[1];",
	);
	let mut module = parse_source(&source)?;
	let theta = module
		.statements
		.iter_mut()
		.find_map(|s| match &mut s.kind {
			StatementKind::Declare {
				name, initializer, ..
			} if name == "theta" => initializer.as_mut(),
			_ => None,
		})
		.or_fail()?;
	theta.kind = ExpressionKind::Capture(0);
	let program = crate::vm::reference::comparison(crate::semantic::admit(
		module,
		CompileLimits::default(),
	)?)?;
	runner::exercise_with(
		&program,
		&RunInputs::default(),
		&Expected::Complete,
		&[ScalarValue::floating(FloatWidth::F64, 0.375)?],
		2,
		runner::starts(2)?,
	)?;
	Ok(())
}

fn finite_conditionals() -> Result<Vec<&'static str>> {
	use crate::{
		SourceId, SourceSnapshot,
		qasm::{ExportLimits, export_syntax},
		semantic::{admit, finite::FiniteOperation},
		syntax::{Expression, ExpressionKind, Statement, StatementKind, parse_source},
	};
	let source = SourceSnapshot::new(
		SourceId::new(1),
		"source.qasm",
		"OPENQASM 3.1; qubit q; bit b; b = measure q;",
	);
	let mut cases = Vec::new();
	for expected in [false, true] {
		let mut module = parse_source(&source)?;
		let name = |s: &str| Expression {
			kind: ExpressionKind::Name(s.into()),
			span: None,
		};
		module.statements.push(Statement {
			kind: StatementKind::Finite {
				operations: vec![FiniteOperation::Conditional {
					bit: 0,
					expected,
					operation: Box::new(FiniteOperation::Reset(0)),
				}],
				qubits: vec![name("q")],
				bits: vec![name("b")],
			},
			span: None,
		});
		let text = export_syntax(&module, ExportLimits::default())?;
		for typed in [
			admit(module, CompileLimits::default())?,
			super::super::import("export.qasm", &text)?.into_typed(),
		] {
			let program = crate::vm::reference::comparison(typed)?;
			inputs::exercise("default", &program)?;
			cases.push("conditional-reset");
		}
	}
	Ok(cases)
}

pub(super) fn compare() -> Result<Vec<&'static str>> {
	type Exercise = fn() -> Result<()>;
	let mut cases = finite_conditionals()?;
	let mut caller = Builder::new()?;
	let q = [caller.qubit("q", 1)?];
	let count = caller.input::<crate::semantic::builder::Uint<64>>("count")?;
	let power = Modifier::UnsignedPower(caller.read(&count)?);
	caller.gate_with_modifiers(GateKind::X, &[], &q, &[power])?;
	let rows = inputs::exercise_source("unsigned-power", caller.finish(CompileLimits::default())?)?;
	cases.extend(std::iter::repeat_n("unsigned-power", rows));
	let singles: &[(&str, Exercise)] = &[
		("captured-pair", captured_pair),
		("dynamic", dynamic),
		("sparse-ids", sparse_ids),
		("rotations", captured_rotations),
	];
	for &(id, compare) in singles {
		compare()?;
		cases.push(id);
	}
	let deep = crate::vm::reference::comparison(deep_array()?.finish(CompileLimits::default())?)?;
	inputs::exercise("default", &deep)?;
	cases.push("deep-array");
	for power in [0, 2] {
		let mut b = Builder::new()?;
		let q = [b.qubit("q", 1)?];
		b.gate_with_modifiers(GateKind::X, &[], &q, &[Modifier::Power(b.integer(power)?)])?;
		b.gate(GateKind::H, &[], &q)?;
		let program = crate::vm::reference::comparison(b.finish(CompileLimits::default())?)?;
		inputs::exercise("default", &program)?;
		cases.push("power");
	}
	Ok(cases)
}
