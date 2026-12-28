//! Checked source interchange, exercised with fresh linkage and no Rust captures.
mod literals;
mod source;
use super::{
	C, CompileLimits, InterpreterLimits, RunInputs, ScalarValue, SourceId, SourceSnapshot, Vector,
};
use crate::{
	Angle, Routine, Unitary,
	classical::FloatWidth,
	qasm::{self, ExportLimits},
	quantum::{Gate, QuantumRegionBuilder},
	semantic::{
		stored::tests::template,
		template::{Argument, Files, Invocation},
	},
	ssa::Captures,
	vm::direct::{self, prepared::prepare_dispatch},
};
use googletest::prelude::*;

fn reimport(text: &str) -> Result<Invocation> {
	let src = SourceSnapshot::new(SourceId::new(71), "export.qasm", text);
	let parsed = qasm::parse(src, &mut qasm::NoIncludes, qasm::ImportLimits::default())?;
	let (files, limits) = Files::new(parsed.sources().clone(), vec![], CompileLimits::default())?;
	let template = qasm::admit_template(parsed.expanded().clone(), parsed.sources(), limits)?;
	Ok(template.invoke(&Captures::default(), &[], &files)?)
}

fn columns(
	source: &Invocation,
	width: usize,
	expected: impl Fn(u64) -> Vec<(u64, C)>,
) -> Result<()> {
	let entry = source.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, limits)?;
	let inputs = RunInputs::default();
	for basis in 0..1_u64.checked_shl(width.try_into()?).or_fail()? {
		let mut plain = Vector::new(width, basis, 73);
		let mut replay = plain.clone();
		let output = direct::run(entry, &mut plain, &inputs, limits)?;
		verify_eq!(
			direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)?,
			output
		)?;
		verify_true!(output.outputs.is_empty())?;
		for result in [plain, replay] {
			verify_eq!(result.stream, 73)?;
			// The vector backend's absolute 2e-12 covers rounding over
			// at most a few dozen small rotations and complex products.
			result.check(&expected(basis))?;
		}
	}
	Ok(())
}

fn turn() -> Result<Routine<Unitary>> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(b.parameter("theta")?)?;
	b.global_phase(theta.clone(), &[])?;
	b.gate(Gate::Rz(theta), &[b.qubit(0)?], &[])?;
	Ok(Routine::<Unitary>::from_region(
		&b.finish()?,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn aliases_keep_one_named_rotation_and_an_independent_equal_definition() -> Result<()> {
	let (input, files) = template(
		"routine first(theta)[1] = capture_0;
 routine other(theta)[1] = capture_1;
 routine copy(theta)[1] = capture_2;
 gate wrapper(theta) q { other(theta) q; }
 def play(qubit q) { wrapper(0.25) q; }
 qubit a; qubit b; play(a); inv @ negctrl @ first(capture_3) b,a;",
	)?;
	let child = turn()?;
	let args = [
		Argument::unitary(0, child.clone()),
		Argument::routine(1, child),
		Argument::routine(2, turn()?),
	];
	let actual = Captures {
		scalars: [ScalarValue::floating(FloatWidth::F64, 0.75)?].into(),
		..Captures::default()
	};
	let caller = input.invoke(&actual, &args, &files)?;
	let text = caller.export_source(ExportLimits::default())?;
	verify_eq!(text.matches("gate ").count(), 3)?;
	verify_eq!(text.matches("gphase(").count(), 2)?;
	verify_false!(text.contains("capture_"))?;
	verify_eq!(text, caller.export_source(ExportLimits::default())?)?;
	let fresh = reimport(&text)?;
	let expected = |i| {
		vec![(
			i,
			C::cis(match i {
				0 => -0.25,
				1 => -0.75,
				2 => 0.125,
				_ => 0.375,
			}),
		)]
	};
	for source in [&caller, &fresh] {
		columns(source, 2, expected)?;
	}
	let imported = super::import("export", &text)?;
	let limits = ExportLimits::default();
	verify_eq!(
		qasm::export(&imported, limits)?,
		qasm::export_typed(imported.typed(), limits)?
	)?;
	let comparison = crate::vm::reference::comparison(imported.into_typed())?;
	for basis in 0..4 {
		let (_, state) = super::compare_sample(&comparison, Vector::new(2, basis, 73))?;
		state.check(&expected(basis))?;
	}
	Ok(())
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "small finite angles and unitary factors"
)]
fn nested_shared_calls_preserve_each_controlled_column() -> Result<()> {
	use crate::quantum::ControlState::{One, Zero};
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let limits = CompileLimits::default();
	let mut h = QuantumRegionBuilder::new(1, 0)?;
	h.parameter("theta")?;
	h.gate(Gate::H, &[h.qubit(0)?], &[])?;
	let h = Routine::<Unitary>::from_region(&h.finish()?, limits)?;
	let pulse = turn()?;
	let zero = pulse.conjugated_by(&h, limits)?;
	let graph = zero.select(&pulse, limits)?;
	let (input, files) = template(
		"routine branch(t)[4] = capture_0;
 gate quest_0_g1 q { x q; }
 qubit[4] q; branch(capture_1) q[0],q[1],q[2],q[3];",
	)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 18,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let result = runner.run(
		&(0usize..=3, any::<bool>(), any::<bool>(), -2.0f64..2.0),
		|(n, adjoint, sign, theta)| {
			let signs = if sign { [One, Zero] } else { [Zero, One] };
			let handle = if adjoint {
				graph.adjoint()
			} else {
				graph.clone()
			}
			.controlled(&signs, limits)?
			.repeat(n)?;
			let caller = input.invoke(
				&Captures {
					scalars: [ScalarValue::floating(FloatWidth::F64, theta)?].into(),
					..Captures::default()
				},
				&[Argument::routine(0, handle)],
				&files,
			)?;
			let text = caller.export_source(ExportLimits::default())?;
			prop_assert_eq!(text.matches("gphase(").count(), 1);
			let fresh = reimport(&text).map_err(|e| TestCaseError::fail(e.to_string()))?;
			let t = theta * f64::from(u8::try_from(n)?) * if adjoint { -1.0 } else { 1.0 };
			let lo = C::cis(0.5 * t);
			let hi = C::cis(1.5 * t);
			for source in [&caller, &fresh] {
				columns(source, 4, |i| {
					if (i & 4 != 0) != sign || (i & 8 != 0) == sign {
						return vec![(i, C::ONE)];
					}
					if i & 2 != 0 {
						return vec![(i, if i & 1 == 0 { lo } else { hi })];
					}
					// H diag(lo,hi) H has equal diagonal and off-diagonal entries.
					vec![(i, (lo + hi) * 0.5), (i ^ 1, (lo - hi) * 0.5)]
				})
				.map_err(|e| TestCaseError::fail(e.to_string()))?;
			}
			Ok(())
		},
	);
	expect_true!(result.is_ok(), "{result:?}");
	Ok(())
}

#[gtest]
fn finite_feedback_keeps_the_signs_inverse_and_bound_arguments() -> Result<()> {
	use crate::{
		SourceMap,
		semantic::{
			builder::{Builder, imports::GateImports as _},
			finite::FiniteOperation as F,
		},
		ssa::RepeatCount,
	};
	let mut b = Builder::new()?;
	let _handle = b.import_gate("turn", turn()?)?;
	let wires = [b.qubit("a", 1)?, b.qubit("b", 1)?];
	let bit = b.output("observed", &b.bitstring::<1>("0")?)?;
	let operations = vec![
		F::Gate {
			gate: crate::GateKind::Rz,
			arguments: vec![0],
			targets: vec![0],
			controls: vec![],
		},
		F::Measure { qubit: 1, bit: 0 },
		F::Conditional {
			bit: 0,
			expected: false,
			operation: Box::new(F::Call {
				declaration: 0,
				arguments: vec![1],
				targets: vec![0],
				controls: vec![(1, false)],
				adjoint: true,
				repeat: RepeatCount::ONE.checked_mul(2)?,
			}),
		},
	];
	b.append_finite_fragment(operations, &wires, &[bit])?;
	let bank = Captures {
		scalars: [
			ScalarValue::floating(FloatWidth::F64, 0.25)?,
			ScalarValue::floating(FloatWidth::F64, 0.75)?,
		]
		.into(),
		..Captures::default()
	};
	let (files, limits) = Files::new(SourceMap::default(), vec![], CompileLimits::default())?;
	let caller = Invocation::structured(b, &bank, &files, limits)?;
	let text = caller.export_source(ExportLimits::default())?;
	let fresh = reimport(&text)?;
	let limits = InterpreterLimits::default();
	for owner in [&caller, &fresh] {
		let entry = owner.verified().runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, limits)?;
		for (basis, angle) in [(0, -0.875), (1, -2.125), (2, -0.125), (3, 0.125)] {
			let mut v = Vector::new(2, basis, 33);
			let mut replay = v.clone();
			let values = RunInputs::default();
			let output = direct::run(entry, &mut v, &values, limits)?;
			verify_eq!(
				direct::run_prepared(entry, &dispatch, &mut replay, &values, limits)?,
				output
			)?;
			verify_eq!(output.completed_measurements, 1)?;
			verify_eq!(
				output.outputs.get("observed"),
				Some(&crate::vm::ClassicalValue::Scalar(ScalarValue::bitstring(
					if basis < 2 { "0" } else { "1" }
				)?))
			)?;
			for state in [v, replay] {
				state.check(&[(basis, C::cis(angle))])?;
			}
		}
	}
	Ok(())
}

fn captures(value: f64) -> Result<Captures> {
	Ok(Captures {
		scalars: [ScalarValue::floating(FloatWidth::F64, value)?].into(),
		..Captures::default()
	})
}

#[gtest]
fn edited_powers_apply_to_the_whole_conjugation_once_per_iteration() -> Result<()> {
	use crate::ssa::{CoherentOperation, RepeatCount, RoutineBody};
	let limits = CompileLimits::default();
	let gate = turn()?.conjugated_by(&turn()?, limits)?;
	let (input, files) =
		template("routine surround(t)[1] = capture_0; qubit q; surround(0.25) q;")?;
	let caller = input.invoke(&Captures::default(), &[Argument::routine(0, gate)], &files)?;
	let mut table = caller.verified().program().clone();
	let id = *caller.declarations().first().or_fail()?;
	let action = table
		.routines
		.iter_mut()
		.filter_map(|row| match &mut row.body {
			RoutineBody::Coherent(body) => Some(body),
			RoutineBody::ControlFlow { .. } => None,
		})
		.flat_map(|body| &mut body.instructions)
		.find(|item| matches!(item.operation, CoherentOperation::Conjugation { .. }))
		.or_fail()?;
	action.modifiers.repeat = RepeatCount::ONE.checked_mul(3)?;
	let edited = table.verify_with_captures(caller.verified().captures().clone(), limits)?;
	let updated = Routine::<Unitary>::from_verified(&edited, id)?;
	let caller = input.invoke(
		&Captures::default(),
		&[Argument::routine(0, updated)],
		&files,
	)?;
	let text = caller.export_source(ExportLimits::default())?;
	verify_eq!(text.matches("pow(3)").count(), 1)?;
	let fresh = reimport(&text)?;
	for owner in [&caller, &fresh] {
		columns(owner, 1, |i| {
			vec![(i, C::cis(if i == 0 { 0.375 } else { 1.125 }))]
		})?;
	}
	Ok(())
}

#[gtest]
fn compact_powers_charge_output_size_and_nesting_at_the_boundary() -> Result<()> {
	let (input, files) = template("routine many(t)[1] = capture_0; qubit q; many(0.25) q;")?;
	let gate = turn()?;
	for times in [1_000_000, usize::MAX] {
		let owner = input.invoke(
			&Captures::default(),
			&[Argument::routine(0, gate.repeat(times)?)],
			&files,
		)?;
		let text = owner.export_source(ExportLimits::default())?;
		verify_lt!(text.len(), 1024)?;
		verify_eq!(text.matches("pow(").count(), 1)?;
		if times == 1_000_000 {
			verify_true!(text.contains("pow(1000000)"))?;
		}
		reimport(&text)?;
		let exact = ExportLimits {
			bytes: text.len(),
			nesting: 3,
		};
		verify_eq!(owner.export_source(exact)?, text)?;
		for limits in [
			ExportLimits {
				bytes: text.len().saturating_sub(1),
				..exact
			},
			ExportLimits {
				nesting: 2,
				..exact
			},
		] {
			let error = owner.export_source(limits).err().or_fail()?;
			verify_true!(matches!(
				error.cause,
				crate::DiagnosticCause::ResourceLimit(_)
			))?;
		}
		verify_eq!(owner.export_source(exact)?, text)?;
	}
	Ok(())
}

#[gtest]
fn bound_and_symbolic_imports_keep_scheduled_order_and_controlled_phase() -> Result<()> {
	use crate::quantum::{Control, ControlState};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let a = builder.parameter("theta")?;
	let b = builder.parameter("phi")?;
	let high = builder.qubit(0)?;
	let low = builder.qubit(1)?;
	let x = builder.gate(Gate::X, &[high], &[])?;
	let z = builder.gate(Gate::Z, &[low], &[])?;
	builder.depend(z, x)?;
	builder.global_phase(
		Angle::parameter(b)?.negated()?,
		&[Control::new(high, ControlState::Zero)],
	)?;
	builder.global_phase(Angle::parameter(a)?, &[])?;
	let region = builder.finish()?;
	let symbolic = Routine::<Unitary>::from_region(&region, limits)?;
	let bound = Routine::<Unitary>::from_bound(&region.bind(&[(a, 0.25), (b, 0.75)])?, limits)?;
	for (source, gate) in [
		(
			"routine step(t,p)[2] = capture_0; qubit[2] q; step(0.25,0.75) q[1],q[0];",
			symbolic,
		),
		(
			"routine step[2] = capture_0; qubit[2] q; step q[1],q[0];",
			bound,
		),
	] {
		let (input, files) = template(source)?;
		let caller = input.invoke(&Captures::default(), &[Argument::routine(0, gate)], &files)?;
		let text = caller.export_source(ExportLimits::default())?;
		verify_lt!(text.find(" z(").or_fail()?, text.find(" x(").or_fail()?)?;
		let fresh = reimport(&text)?;
		for source in [&caller, &fresh] {
			columns(source, 2, |i| {
				let phase = C::cis(if i & 2 == 0 { 0.25 } else { -0.5 });
				vec![(
					i ^ 2,
					if i & 1 == 0 {
						phase
					} else {
						C::new(-phase.re, -phase.im)
					},
				)]
			})?;
		}
	}
	Ok(())
}

#[gtest]
fn aliases_never_turn_a_gate_call_into_a_modifier() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let gate = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	for first in [
		"adjoint", "routine", "oracle", "negctrl", "pow", "inv", "ctrl",
	] {
		let (input, files) = template(&format!(
			"routine {first}[1] = capture_0; routine flip[1] = capture_1; qubit q; flip q;"
		))?;
		let caller = input.invoke(
			&Captures::default(),
			&[
				Argument::routine(0, gate.clone()),
				Argument::routine(1, gate.clone()),
			],
			&files,
		)?;
		let text = caller.export_source(ExportLimits::default())?;
		verify_eq!(text.matches("gate ").count(), 1)?;
		let fresh = reimport(&text).with_failure_message(|| format!("alias {first}: {text}"))?;
		columns(&fresh, 1, |i| vec![(i ^ 1, C::ONE)])?;
	}
	Ok(())
}

#[gtest]
fn finite_indices_bind_before_measurements_and_retain_earlier_errors() -> Result<()> {
	use crate::{
		SourceMap,
		classical::ValueError,
		semantic::{
			builder::{Bool, Builder, Int, imports::GateImports as _},
			finite::FiniteOperation as F,
		},
		ssa::RepeatCount,
		vm::RuntimeCause,
	};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let flip = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	for divide in [false, true] {
		let mut b = Builder::new()?;
		let _handle = b.import_gate("flip", flip.clone())?;
		let m = b.qubit("m", 1)?;
		let q = b.qubit("q", 2)?;
		let bit = b.output("b", &b.bitstring::<1>("0")?)?;
		let index = b.read(&bit)?.cast::<Bool>()?.cast::<Int<64>>()?;
		let index = if divide {
			b.integer::<64>(1)?.divide(&index)?
		} else {
			index
		};
		let wires = [m, b.index(&q, &index)?];
		b.append_finite_fragment(
			vec![
				F::Measure { qubit: 0, bit: 0 },
				F::Call {
					declaration: 0,
					arguments: vec![],
					targets: vec![1],
					controls: vec![],
					adjoint: false,
					repeat: RepeatCount::ONE,
				},
			],
			&wires,
			&[bit],
		)?;
		let (files, limits) = Files::new(SourceMap::default(), vec![], CompileLimits::default())?;
		let caller = Invocation::structured(b, &Captures::default(), &files, limits)?;
		let text = caller.export_source(ExportLimits::default())?;
		let fresh = reimport(&text)?;
		for source in [&caller, &fresh] {
			let entry = source.verified().runnable().or_fail()?;
			let limits = InterpreterLimits::default();
			let dispatch = prepare_dispatch(entry, limits)?;
			let inputs = RunInputs::default();
			for prepared in [false, true] {
				let mut state = Vector::new(3, 1, 73);
				let result = if prepared {
					direct::run_prepared(entry, &dispatch, &mut state, &inputs, limits)
				} else {
					direct::run(entry, &mut state, &inputs, limits)
				};
				if divide {
					let error = result.err().or_fail()?;
					verify_true!(matches!(
						error.cause,
						RuntimeCause::Value(ValueError::DivisionByZero)
					))?;
					verify_eq!(error.completed_measurements, 0)?;
				} else {
					verify_eq!(result?.completed_measurements, 1)?;
					state.check(&[(3, C::ONE)])?;
				}
			}
		}
	}
	Ok(())
}
