//! Match the discovered token trees against real Rust invocations of
//! `circuit!`. Every occurrence needs an explicit disposition.
use super::{
	Angle, C, ClassicalValue, Dense, Expected, Fixture, Gate, Mat, MatrixPolicy, NumericalOperator,
	Program, QuantumRegionBuilder, RunInputs, ScalarValue, ValueError, freeze, phased_flip,
	target_input,
};
use crate::classical::FloatWidth;
use googletest::{Result, prelude::*};
use quest_compile::{Constructed, LanguageError, OracleFragment, circuit};
use std::f64::consts::FRAC_1_SQRT_2;

type Built = Program<Constructed>;

fn columns(fixture: &Fixture<'_>, inputs: &RunInputs, expected: &Expected) -> Result<()> {
	check_columns::<false>(fixture, inputs, expected)?;
	check_columns::<true>(fixture, inputs, expected)
}

fn check_columns<const DENSITY: bool>(
	fixture: &Fixture<'_>,
	inputs: &RunInputs,
	expected: &Expected,
) -> Result<()> {
	verify_that!(fixture.plan.num_qubits(), le(4))?;
	let mut starts = Vec::new();
	let last = (1usize << fixture.plan.num_qubits()).saturating_sub(1);
	let plus = [
		(0, C::from(FRAC_1_SQRT_2)),
		(last, C::new(0., FRAC_1_SQRT_2)),
	];

	for column in 0..=last {
		starts.push(Dense::<DENSITY>::new(fixture.plan, &[(column, C::ONE)], 0));
	}
	starts.push(Dense::<DENSITY>::new(fixture.plan, &plus, 3));
	fixture.compare(starts, inputs, expected)?;
	Ok(())
}

fn run(program: Built) -> Result<()> {
	columns(
		&Fixture::new(&program.compile()?)?,
		&RunInputs::default(),
		&Expected::Complete,
	)
}

fn unsigned_power(program: Built) -> Result<()> {
	let plan = program.compile()?;
	let fixture = Fixture::new(&plan)?;
	for count in [0, 2] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"n",
			ClassicalValue::Scalar(ScalarValue::unsigned(
				crate::classical::Width::new(8)?,
				count,
			)?),
		)?;
		columns(&fixture, &inputs, &Expected::Complete)?;
	}
	Ok(())
}

fn arity(program: Built) -> Result<()> {
	verify_true!(matches!(
		program.verify(),
		Err(LanguageError::Capture { index: 0 })
	))
}

fn branch(program: Built) -> Result<()> {
	let plan = program.compile()?;
	let fixture = Fixture::new(&plan)?;
	for flag in [false, true] {
		let mut inputs = RunInputs::default();
		inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(flag)))?;
		columns(&fixture, &inputs, &Expected::Complete)?;
	}
	Ok(())
}

fn angle_input(program: Built) -> Result<()> {
	let mut inputs = RunInputs::default();
	inputs.insert(
		"angle_in",
		ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, 0.7)?),
	)?;
	columns(
		&Fixture::new(&program.compile()?)?,
		&inputs,
		&Expected::Complete,
	)
}

fn dynamic(program: Built) -> Result<()> {
	let plan = program.compile()?;
	let fixture = Fixture::new(&plan)?;
	for (target, theta, expected) in [
		(1, 0.1, Expected::Complete),
		(2, -0.7, Expected::Complete),
		(
			3,
			0.1,
			Expected::Value(ValueError::Index {
				index: 3,
				length: 3,
			}),
		),
		(0, 0.1, Expected::Alias),
	] {
		let mut inputs = target_input(target)?;
		inputs.insert(
			"theta",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
		)?;
		columns(&fixture, &inputs, &expected)?;
	}
	Ok(())
}

fn tokens(source: &str) -> Result<String> {
	Ok(source.parse::<proc_macro2::TokenStream>()?.to_string())
}

macro_rules! sample {
	($key:expr, $test:ident, $($log:ident == $expected:expr,)? {$($body:tt)*}) => {
		if $key == tokens(stringify!($($body)*))? {
			let program = circuit! { $($body)* }?;
			$(verify_eq!($log, $expected)?;)?
			return $test(program);
		}
	};
}

// The trybuild harness must compile these Rust sources as failures.
// A change of either the file or its token body requires classification.
fn ui(name: &str, key: &str) -> Result<()> {
	let expected = match name {
		"oracle_capture_type.rs" => stringify!(oracle block[1] = ${0.5}; qubit q; block q;),
		"oracle_inverse.rs" => stringify!(oracle block[1] = ${fragment}; qubit q; inv @ block q;),
		"oracle_signed_power.rs" => stringify!(
			oracle block[2] = ${body}; qubit[2] q; int n = -1; pow(n) @ block q[0], q[1];
		),
		"oracle_hidden_power.rs" => stringify!(
			oracle block[1] = ${body};
			gate inner a { block a; }
			gate unused a { if (false) { pow(0) @ pow(-2) @ pow(-3) @ inner a; } }
		),
		"oracle_double_inverse.rs" => stringify!(
			oracle block[1] = ${body};
			gate inner a { block a; }
			gate outer a { inner a; }
			qubit q; inv @ inv @ pow(0) @ outer q;
		),
		"oracle_wrapped_inverse.rs" => stringify!(
			oracle block[2] = ${body};
			gate wrapper a, b { block a, b; }
			qubit[2] q; inv @ wrapper q[0], q[1];
		),
		"structured_capture_type.rs" => stringify!(qubit q; rx(${true}) q;),
		_ => return fail!("unknown compile-fail capture"),
	};
	verify_eq!(key, tokens(expected)?)
}

pub(in super::super) fn exercise(path: &str, key: &str) -> Result<()> {
	let name = path.rsplit('/').next().or_fail()?;
	if path.contains("/tests/ui/") {
		return ui(name, key);
	}
	match name {
		"adapter.rs" => {
			// The adapter parser test names two placeholder expressions.
			let first = || 0.125_f64;
			let second = || -0.375_f64;
			sample!(key, run, {qubit q; gate f(a) q { rx(a) q; } while (true) { f(${first()}) q; ry(${second()}) q; break; }});
			fail!("unclassified adapter capture")
		}
		"oracle_contract.rs" => oracle_contract(key),
		"oracle_runtime.rs" => oracle_runtime(key),
		"structured_runtime.rs" => runtime(key),
		"worker_contract.rs" => amplified(key),
		"tutorials.rs" => tutorials(key),
		"finite_semantic_contract.rs" | "macro_renamed.rs" | "unified_program.rs"
			if key.starts_with("oracle ") =>
		{
			mixed(key)
		}
		_ => scalar(key),
	}
}

fn scalar(key: &str) -> Result<()> {
	if key == tokens(stringify!(qubit q; rx(${f64::NAN}) q;))? {
		return verify_true!(matches!(
			circuit! {qubit q; rx(${f64::NAN}) q;},
			Err(LanguageError::Value(
				quest_compile::language::classical::ValueError::NonFinite
			))
		));
	}
	sample!(key, run, {qubit q;rz(${Angle::pi(1,4)?}) q;});
	sample!(key, run, {qubit q;rz(${Angle::pi(0,1)?}) q;});
	sample!(key, run, {qubit q;rz(${0.0_f64}) q;});
	sample!(key, run, {qubit[2] q; negctrl @ ry(${0.23_f64}) q[1],q[0];});
	let mut visits = Vec::new();
	sample!(key, run, visits == [1,2], {qubit q;rz(${{visits.push(1);Angle::pi(1,4)?}}) q;rx(${{visits.push(2);0.25}}) q;rz(pi/4) q;});
	let __quest_builder = 0.125;
	sample!(key, run, visits == [1,2], {
		qubit[3] q;
		rx(${ { visits.push(1); __quest_builder } }) q[0];
		ry(${ { visits.push(2); 0.25 } }) q[1];
		negctrl @ inv @ rz(2*pi) q[2],q[1];
		ctrl @ gphase(pi / 2) q[2];
		U(pi/3, pi/5, -pi/7) q[0];
		barrier q[0],q[1]; reset q[0];
	});
	sample!(key, run, visits == [1,2], {
		qubit q; bit c;
		rx(${ { visits.push(1); 0.125 } }) q;
		gphase(${ { visits.push(2); 0.25 } });
		c = measure q; reset q; barrier; measure q -> c;
	});
	sample!(key, run, visits == [1], {
		gate turn(a) q { rz(a) q; }
		def twice(qubit q, float a) { turn(a) q; turn(a) q; }
		qubit q; int count = 0;
		while (count < 3) { twice(q, ${{ visits.push(1); 0.25 }}); count += 1; }
	});
	let (__captures, __tokens, __value) = (0.125, 0.25, 0.5);
	sample!(key, run, {qubit q; rx(${__captures}) q; ry(${__tokens}) q; rz(${__value}) q;});
	let mut reads = Vec::new();
	sample!(key, run, reads == [()], {qubit q; rx(${{ reads.push(()); 0.2 }}) q; h q; h q;});
	fail!("unclassified scalar capture")
}

fn single(gate: Gate) -> Result<OracleFragment> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(gate, &[b.qubit(0)?], &[])?;
	freeze(b)
}

fn mixed(key: &str) -> Result<()> {
	let oracle = single(Gate::H)?;
	let mut visits = Vec::new();
	sample!(key, run, visits == [0,1], {
		oracle body[1] = ${{ visits.push(0); oracle }};
		qubit q; rz(${{ visits.push(1); Angle::pi(1, 8)? }}) q; body q;
	});
	let fragment = oracle;
	let exact = Angle::pi(1, 4)?;
	sample!(key, run, {
		oracle my_oracle[1] = ${fragment};
		qubit q; rz(${exact}) q; rx(${0.25_f64}) q; my_oracle q;
	});
	let oracle = single(Gate::X)?;
	sample!(key, branch, {
		oracle block[1] = ${oracle.clone()};
		gate wrapper a { block a; }
		input bool flag; qubit q; x q; if (flag) { wrapper q; }
	});
	sample!(key, run, {oracle block[1] = ${oracle}; gate wrapper a { block a; } qubit q; x q;});
	fail!("unclassified mixed capture")
}

fn oracle_contract(key: &str) -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	b.gate(Gate::S, &[b.qubit(1)?], &[])?;
	b.global_phase(Angle::radians(0.25)?, &[])?;
	let body = freeze(b)?;
	let mut captures = 0usize;
	sample!(key, run, captures == 1, {
		oracle block[2] = ${{ captures = captures.saturating_add(1); body.clone() }};
		qubit[3] q; block q[2], q[0]; adjoint @ negctrl @ block q[1], q[2], q[0];
	});
	sample!(key, run, {
		oracle first[2] = ${body.clone()}; oracle second[2] = ${body};
		gate pair a, b { first a, b; second b, a; }
		qubit[3] q; adjoint @ negctrl @ pair q[1], q[2], q[0];
	});
	sample!(key, arity, {oracle wrong[1] = ${body}; qubit q; wrong q;});
	sample!(key, unsigned_power, {
		oracle block[2] = ${body};
		gate wrapper a, b { adjoint @ pow(1 + 1) @ block a, b; }
		qubit[2] q;
		input uint[8] n;
		pow(n) @ wrapper q[0], q[1];
	});
	fail!("unclassified compiler oracle")
}

fn oracle_runtime(key: &str) -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	b.numerical(phased_flip()?, &[b.qubit(0)?], &[])?;
	b.gate(Gate::H, &[b.qubit(1)?], &[])?;
	b.global_phase(Angle::radians(0.37)?, &[])?;
	let body = freeze(b)?;
	sample!(key, run, {
		oracle block[2] = ${body.clone()};
		gate wrapper a,b { block a,b; }
		qubit[3] q; h q[1];
		negctrl @ wrapper q[1],q[2],q[0];
		adjoint @ negctrl @ wrapper q[1],q[2],q[0];
	});
	sample!(key, run, {oracle unused[2] = ${body}; qubit q; x q;});
	fail!("unclassified runtime oracle")
}

fn check_gain(program: Built) -> Result<()> {
	let plan = program.compile()?;
	let fixture = Fixture::new(&plan)?;
	columns(&fixture, &RunInputs::default(), &Expected::Complete)?;
	// On |00> all four forms apply 2I after Rz(0.2), even under the negative control.
	fixture.check_pure(&[(0, C::ONE)], &[(0, C::from_polar(2., -0.1))])
}

fn amplified(key: &str) -> Result<()> {
	// The worker counterexample intentionally uses 2I. Keep all of its gain.
	let matrix = Mat::from_fn(2, 2, |r, c| C::from(if r == c { 2. } else { 0. }));
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.numerical(
		NumericalOperator::from_view(matrix, MatrixPolicy::default())?,
		&[b.qubit(0)?],
		&[],
	)?;
	let fragment = OracleFragment::builder(b.finish()?.bind(&[])?)
		.matrix_tolerance(10.)?
		.build()?;
	sample!(key, check_gain, {oracle amplified[1] = ${fragment.clone()}; qubit[2] q; rz(0.2) q[0]; amplified q[0];});
	sample!(key, check_gain, {oracle amplified[1] = ${fragment.clone()}; gate outer a { amplified a; } qubit[2] q; rz(0.2) q[0]; outer q[0];});
	sample!(key, check_gain, {oracle amplified[1] = ${fragment.clone()}; qubit[2] q; rz(0.2) q[0]; negctrl @ amplified q[1], q[0];});
	sample!(key, check_gain, {oracle amplified[1] = ${fragment.clone()}; qubit[2] q; rz(0.2) q[0]; adjoint @ amplified q[0];});
	fail!("unclassified worker capture")
}

fn tutorials(key: &str) -> Result<()> {
	{
		let mut captured = Vec::new();
		sample!(key, run, captured == [()], {
			gate turn(theta) q { rz(theta) q; }
			qubit q; output int iterations = 0; h q;
			for int i in [0:3] { turn(${{ captured.push(()); 0.125 }}) q; iterations += 1; }
		});
	}
	let mut captures = 0usize;
	sample!(key, run, captures == 1, {
		qubit q; int completed = 0;
		while (completed < int(${2.0_f64})) {
			rz(${{ captures = captures.saturating_add(1); 0.17_f64 }}) q;
			completed += 1;
		}
	});
	fail!("unclassified tutorial capture")
}

fn runtime(key: &str) -> Result<()> {
	use quest_compile as quest;
	let mut captures = Vec::new();
	sample!(key, run, captures == [1], {
		gate turn(a) q { rz(a) q; }
		qubit q; output int count=0;
		h q; while(count<3) { turn(${{captures.push(1); 0.25}}) q; count+=1; }
	});
	sample!(key, dynamic, {
		input float theta; input int target;
		qubit[3] q; h q[0];
		negctrl @ gphase(${quest::Angle::pi(1, 4)?}) q[0];
		ctrl @ rz(0.25) q[0], q[1]; rx(theta) q[1];
		negctrl @ inv @ rx(theta) q[0], q[target];
	});
	let (phi, lambda) = (-0.4_f64, 0.2_f64);
	sample!(key, angle_input, {
		input float angle_in; qubit[2] q; h q[0];
		negctrl @ inv @ U(angle_in, ${phi}, ${lambda}) q[0], q[1];
		x q[0]; negctrl @ inv @ sx q[0], q[1]; x q[0];
	});
	if key == tokens(stringify!(qubit q; x q; rz(${angle}) q; rz(${angle}) q;))? {
		for angle in [0.25, -0.5] {
			run(circuit! {qubit q; x q; rz(${angle}) q; rz(${angle}) q;}?)?;
		}
		return Ok(());
	}
	if key == tokens(stringify!(qubit q; x q; rz(${angle}) q;))? {
		for angle in [0.75, 0.25, -0.5] {
			run(circuit! {qubit q; x q; rz(${angle}) q;}?)?;
		}
		return Ok(());
	}
	fail!("unclassified runtime capture")
}
