use googletest::prelude::*;
use quest::{Complex64, Environment, InterpreterLimits, Program, QubitCount, RunInputs, circuit};

fn isolated(name: &str, body: impl FnOnce() -> Result<()>) -> Result<()> {
	if std::env::var("QUEST_STRUCTURED_TEST").as_deref() == Ok(name) {
		return body();
	}
	let status = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env("QUEST_STRUCTURED_TEST", name)
		.status()?;
	expect_true!(status.success());
	Ok(())
}
#[gtest]
fn structured_feedback_and_density_reset_preserve_observations() -> Result<()> {
	isolated(
		"structured_feedback_and_density_reset_preserve_observations",
		|| {
			let environment = Environment::builder().build().or_fail()?;
			let program = circuit! {
				qubit[2] q;
				output bit outcome;
				h q[0]; cx q[0],q[1];
				outcome = measure q[0];
				if (bool(outcome)) { x q[1]; }
				reset q[0];
			}?;
			let mut prepared = environment
				.prepare((program).verify()?.compile()?)
				.or_fail()?;
			let mut state = environment
				.state_vector(QubitCount::new(2).or_fail()?)
				.or_fail()?;
			let result = prepared.run(&mut state, &RunInputs::default()).or_fail()?;
			expect_true!(result.outputs.contains_key("outcome"));
			expect_eq!(result.completed_measurements, 1);
			expect_eq!(result.completed_resets, 1);
			expect_that!(state.amplitude(0).or_fail()?.re, near(1., 1e-13));
			let mut density = environment
				.density_matrix(QubitCount::new(2).or_fail()?)
				.or_fail()?;
			let result = prepared
				.run(&mut density, &RunInputs::default())
				.or_fail()?;
			expect_eq!(result.completed_measurements, 1);
			expect_eq!(result.completed_resets, 1);
			expect_that!(density.entry(0, 0).or_fail()?.re, near(1., 1e-13));
			Ok(())
		},
	)
}
#[gtest]
fn measurements_and_resets_accumulate_across_calls_in_a_loop() -> Result<()> {
	isolated(
		"measurements_and_resets_accumulate_across_calls_in_a_loop",
		|| {
			use quest_compile::language::{
				classical::{ScalarValue, ValueError, Width},
				vm::RuntimeCause,
			};
			let text = "
			def trial(qubit a, qubit b, int stop) {
				x a;
				int before = 1 / (stop - 1);
				bit observed = measure a;
				int between = 1 / (stop - 2);
				reset a;
				reset b;
				int after = 1 / (stop - 3);
			}
			input int point;
			qubit[2] q;
			for int i in [0:1] { trial(q[0], q[1], point - 3*i); }
			output bit answer = measure q[0];";
			let program = Program::parse(text, "trial.qasm")?.verify()?.compile()?;
			let environment = Environment::builder().build()?;
			let mut prepared = environment.prepare(program)?;
			let mut state = environment.state_vector(QubitCount::new(2)?)?;
			for (point, measurements, resets, expression) in [
				(1, 0, 0, "1 / (stop - 1)"),
				(2, 1, 0, "1 / (stop - 2)"),
				(3, 1, 2, "1 / (stop - 3)"),
				(5, 2, 2, "1 / (stop - 2)"),
			] {
				state.init_zero()?;
				let mut inputs = RunInputs::default();
				inputs.insert(
					"point",
					quest::ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, point)?),
				)?;
				let Err(quest::Error::StructuredExecution(error)) =
					prepared.run(&mut state, &inputs)
				else {
					return fail!("expected a division by zero at {point}");
				};
				expect_true!(matches!(
					error.cause,
					RuntimeCause::Value(ValueError::DivisionByZero)
				));
				expect_eq!(error.completed_measurements, measurements);
				expect_eq!(error.completed_resets, resets);
				expect_true!(matches!(
					state.amplitude(0),
					Err(quest::Error::IndeterminateRegister)
				));
				expect_true!(matches!(
					prepared.run(&mut state, &inputs),
					Err(quest::Error::IndeterminateRegister)
				));
				let diagnostic = error.diagnostic();
				expect_eq!(diagnostic.provenance.execution.len(), 2);
				expect_eq!(
					diagnostic.labels.first().or_fail()?.span.range().start,
					text.find(expression).or_fail()?
				);
			}
			state.init_zero()?;
			let mut inputs = RunInputs::default();
			inputs.insert(
				"point",
				quest::ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 0)?),
			)?;
			let output = prepared.run(&mut state, &inputs)?;
			expect_eq!(output.completed_measurements, 3);
			expect_eq!(output.completed_resets, 4);
			expect_eq!(
				output.outputs["answer"].as_scalar().or_fail()?.raw_bits()?,
				0
			);
			Ok(())
		},
	)
}

#[gtest]
fn loop_conversion_overflow_names_the_operand_and_call_context() -> Result<()> {
	isolated(
		"loop_conversion_overflow_names_the_operand_and_call_context",
		|| {
			use quest_compile::language::{
				classical::{FloatWidth, ScalarValue, ValueError},
				vm::RuntimeCause,
			};
			let environment = Environment::builder().build()?;
			let mut state = environment.state_vector(QubitCount::new(1)?)?;
			let mut inputs = RunInputs::default();
			inputs.insert(
				"stop",
				quest::ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, 1e100)?),
			)?;
			for (iterable, operand) in [
				("[bound:0]", "bound"),
				("[0:bound]", "bound"),
				("{0.0, bound}", "0.0, bound"),
				("values", "values"),
			] {
				let source = format!(
					"def trial(qubit target, float bound) {{
						array[float,1] values = {{bound}};
						x target;
						for int i in {iterable} {{ h target; }}
					}}
					input float stop; qubit q; trial(q, stop);"
				);
				let program = Program::parse(&source, "loop.qasm")?.verify()?.compile()?;
				let mut prepared = environment.prepare(program)?;
				state.init_zero()?;
				let Err(quest::Error::StructuredExecution(error)) =
					prepared.run(&mut state, &inputs)
				else {
					return fail!("expected conversion overflow in {iterable}");
				};
				expect_true!(matches!(
					error.cause,
					RuntimeCause::Value(ValueError::Overflow)
				));
				let diagnostic = error.diagnostic();
				expect_eq!(diagnostic.provenance.execution.len(), 2);
				let span = diagnostic.labels.first().or_fail()?.span;
				expect_eq!(span.range().start, source.rfind(operand).or_fail()?);
				expect_eq!(diagnostic.sources.slice(span)?, operand);
			}
			Ok(())
		},
	)
}

#[gtest]
fn runtime_loop_captures_once_and_reports_step_failure_location() -> Result<()> {
	isolated(
		"runtime_loop_captures_once_and_reports_step_failure_location",
		|| {
			let mut captures = Vec::new();
			let program = circuit! {
				gate turn(a) q { rz(a) q; }
				qubit q; output int count=0;
				h q;
				while(count<3) { turn(${{captures.push(1); 0.25}}) q; count+=1; }
			}?;
			expect_eq!(captures, vec![1]);
			let (macro_diagnostic, source_diagnostic) = {
				let environment = Environment::builder().build().or_fail()?;
				let mut prepared = environment
					.prepare((program).verify()?.compile()?)
					.or_fail()?;
				let mut state = environment
					.state_vector(QubitCount::new(1).or_fail()?)
					.or_fail()?;
				let result = prepared.run(&mut state, &RunInputs::default()).or_fail()?;
				expect_eq!(
					result
						.outputs
						.get("count")
						.and_then(|value| value.as_scalar())
						.map(quest_compile::language::classical::ScalarValue::to_i128),
					Some(Ok(3))
				);
				expect_that!(
					state.amplitude(0).or_fail()?.im,
					near(-0.375_f64.sin() / 2_f64.sqrt(), 1e-13)
				);
				let looping = circuit! {qubit q; while(true){x q;}}?;
				let mut loop_plan = environment
					.prepare((looping).verify()?.compile()?)
					.or_fail()?;
				let error = loop_plan
					.run_with_limits(
						&mut state,
						&RunInputs::default(),
						InterpreterLimits {
							steps: 100,
							..InterpreterLimits::default()
						},
					)
					.unwrap_err();
				let quest::Error::StructuredExecution(error) = error else {
					fail!("structured error expected")?;
					return Ok(());
				};
				expect_true!(matches!(
					error.cause,
					quest_compile::language::vm::RuntimeCause::StepLimit
				));
				expect_eq!(error.completed_measurements, 0);
				expect_eq!(error.completed_resets, 0);
				expect_false!(error.context.is_empty());
				let macro_diagnostic = error.diagnostic().clone();
				expect_true!(macro_diagnostic.labels.is_empty());
				expect_true!(
					macro_diagnostic
						.notes
						.iter()
						.any(|note| note.contains("Rust source location:"))
				);
				expect_true!(matches!(
					macro_diagnostic.provenance.entity,
					Some(quest_compile::language::diagnostic::Entity::Operation(_))
				));
				expect_false!(macro_diagnostic.provenance.execution.is_empty());

				let sourced = Program::parse(
					"qubit q; input int value; if (value > 0) { x q; }",
					"runtime.qasm",
				)?;
				let mut source_plan = environment
					.prepare((sourced).verify()?.compile()?)
					.or_fail()?;
				state.init_zero()?;
				let source_error = source_plan
					.run(&mut state, &RunInputs::default())
					.unwrap_err();
				let source_diagnostic = source_error.diagnostic().or_fail()?.clone();
				expect_eq!(source_diagnostic.labels.len(), 1);
				(macro_diagnostic, source_diagnostic)
			};
			expect_false!(quest_sys::is_quest_env_init());
			quest_sys::finalize_quest_env().or_fail()?;
			macro_diagnostic.validate_sources()?;
			source_diagnostic.validate_sources()?;
			#[cfg(feature = "codespan-reporting")]
			expect_true!(
				quest_compile::language::diagnostic::render_plain(&source_diagnostic)?
					.contains("runtime.qasm")
			);
			expect_false!(
				source_diagnostic
					.sources
					.slice(source_diagnostic.labels[0].span)?
					.is_empty()
			);
			expect_eq!(
				source_diagnostic
					.sources
					.get(quest_compile::language::SourceId::new(1))
					.or_fail()?
					.name(),
				"runtime.qasm"
			);
			Ok(())
		},
	)
}
#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent finite two-qubit analytical matrix fixture"
)]
fn standard_cu_and_cx_preserve_full_phase_on_each_basis_column() -> Result<()> {
	isolated(
		"standard_cu_and_cx_preserve_full_phase_on_each_basis_column",
		|| {
			let environment = Environment::builder().build().or_fail()?;
			let program = circuit! {
				include "stdgates.inc";
				qubit[2] q;
				cu(0.7,-0.4,0.2,0.3) q[1],q[0];
				CX q[1],q[0];
			}?;
			let mut prepared = environment
				.prepare((program).verify()?.compile()?)
				.or_fail()?;
			let mut state = environment
				.state_vector(QubitCount::new(2).or_fail()?)
				.or_fail()?;
			let cis = |x: f64| Complex64::new(x.cos(), x.sin());
			// The specification's active block is exp(i gamma) U3.1, then CX.
			// U3.1 includes exp(i theta/2) relative to the conventional Euler matrix.
			let c = 0.35_f64.cos();
			let s = 0.35_f64.sin();
			let u = [
				[cis(0.65) * c, -cis(0.85) * s],
				[cis(0.25) * s, cis(0.45) * c],
			];
			for column in 0..4 {
				state.init_zero().or_fail()?;
				if column & 1 != 0 {
					state.x(0).or_fail()?;
				}
				if column & 2 != 0 {
					state.x(1).or_fail()?;
				}
				prepared.run(&mut state, &RunInputs::default()).or_fail()?;
				for row in 0..4 {
					let expected = if column < 2 {
						if row == column {
							Complex64::new(1., 0.)
						} else {
							Complex64::new(0., 0.)
						}
					} else if row >= 2 {
						u[(row - 2) ^ 1][column - 2]
					} else {
						Complex64::new(0., 0.)
					};
					expect_that!(
						(state.amplitude(row).or_fail()? - expected).norm(),
						near(0., 1e-13)
					);
				}
			}
			Ok(())
		},
	)
}

fn finite_rotations(theta: f64, target: Option<usize>) -> Result<Program<quest::Executable>> {
	use quest::{Angle, Control, ControlState, Gate, QuantumRegionBuilder};
	let mut region = QuantumRegionBuilder::new(3, 0)?;
	let control = region.qubit(0)?;
	let negative = [Control::new(control, ControlState::Zero)];
	let positive = [Control::new(control, ControlState::One)];
	let first = region.qubit(1)?;
	region.gate(Gate::H, &[control], &[])?;
	region.global_phase(Angle::pi(1, 4)?, &negative)?;
	region.gate(Gate::Rz(Angle::radians(0.25)?), &[first], &positive)?;
	region.gate(Gate::Rx(Angle::radians(theta)?), &[first], &[])?;
	if let Some(target) = target {
		region.gate(
			Gate::Rx(Angle::radians(-theta)?),
			&[region.qubit(target)?],
			&negative,
		)?;
	}
	Ok(Program::from_region(region.finish()?, &[])?
		.verify()?
		.compile()?)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent bounded three-qubit complex fixture"
)]
fn prepared_static_dispatch_is_reused_with_dynamic_inputs_and_full_phase() -> Result<()> {
	isolated(
		"prepared_static_dispatch_is_reused_with_dynamic_inputs_and_full_phase",
		|| {
			use quest_compile::language::{
				classical::{FloatWidth, ScalarValue, ValueError, Width},
				vm::RuntimeCause,
			};
			let environment = Environment::builder().build()?;
			let program = circuit! {
				input float theta;
				input int target;
				qubit[3] q;
				h q[0];
				negctrl @ gphase(${quest::Angle::pi(1, 4)?}) q[0];
				ctrl @ rz(0.25) q[0], q[1];
				rx(theta) q[1];
				negctrl @ inv @ rx(theta) q[0], q[target];
			}?
			.verify()?
			.compile()?;
			let mut library = quest::preparation::GateRecipeLibrary::default();
			let mut prepared = environment.prepare_with_library(program, &mut library)?;
			expect_eq!(prepared.prepared_static_gates(), 3);
			expect_eq!(prepared.preparation_report().shared_decompositions, 3);
			let library_bytes = library.retained_bytes();
			let prepared_bytes = environment.allocated_bytes();
			let mut actual = environment.state_vector(QubitCount::new(3)?)?;
			let mut fixed = environment.state_vector(QubitCount::new(3)?)?;
			for (target, theta) in [(1usize, 0.1), (2, -0.7), (3, 0.1), (1, 0.1)] {
				actual.init_zero()?;
				fixed.init_zero()?;
				let mut inputs = RunInputs::default();
				inputs.insert(
					"theta",
					quest::ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
				)?;
				inputs.insert(
					"target",
					quest::ClassicalValue::Scalar(ScalarValue::signed(
						Width::new(64)?,
						i128::try_from(target)?,
					)?),
				)?;
				let result = prepared.run(&mut actual, &inputs);
				let applied_target = if target == 3 {
					let quest::Error::StructuredExecution(error) = result.unwrap_err() else {
						return fail!("expected a structured index error");
					};
					expect_true!(matches!(
						error.cause,
						RuntimeCause::Value(ValueError::Index {
							index: 3,
							length: 3
						})
					));
					expect_eq!(error.completed_measurements, 0);
					expect_eq!(error.completed_resets, 0);
					None
				} else {
					let result = result?;
					expect_eq!(result.completed_measurements, 0);
					expect_eq!(result.completed_resets, 0);
					Some(target)
				};
				let mut finite = environment.prepare(finite_rotations(theta, applied_target)?)?;
				expect_eq!(
					finite.prepared_static_gates(),
					if target == 3 { 4 } else { 5 }
				);
				finite.run(&mut fixed, &RunInputs::default())?;

				// The first four gates populate only q[2] = 0. The two q[0]
				// branches acquire different scalar phases before the first Rx.
				let phase = Complex64::from_polar(1.0, std::f64::consts::FRAC_PI_4);
				let inverse_sqrt_two = 2.0_f64.sqrt().recip();
				let c = (theta / 2.0).cos();
				let sine = Complex64::new(0.0, -(theta / 2.0).sin());
				let controlled = Complex64::from_polar(1.0, -0.125);
				let prefix = |index| match index {
					0 => phase * inverse_sqrt_two * c,
					1 => controlled * inverse_sqrt_two * c,
					2 => phase * inverse_sqrt_two * sine,
					3 => controlled * inverse_sqrt_two * sine,
					_ => Complex64::default(),
				};
				for index in 0..8 {
					// Rx(-theta) = cos(theta/2) I + i sin(theta/2) X.
					let value = match applied_target {
						Some(wire) if index & 1 == 0 => {
							prefix(index) * c - prefix(index ^ (1 << wire)) * sine
						}
						_ => prefix(index),
					};
					// Only the successful structured runs have specified amplitudes.
					if applied_target.is_some() {
						expect_that!((actual.amplitude(index)? - value).norm(), lt(2e-14));
					}
					expect_that!((fixed.amplitude(index)? - value).norm(), lt(2e-14));
				}
			}
			drop(fixed);
			drop(actual);
			expect_eq!(environment.allocated_bytes(), prepared_bytes);
			expect_eq!(library.len(), 3);
			expect_eq!(library.retained_bytes(), library_bytes);
			expect_eq!(prepared.prepared_static_gates(), 3);
			Ok(())
		},
	)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Analytical adjoints of two bounded one-qubit matrices"
)]
fn controlled_inverse_u_and_sx_preserve_both_branch_phases() -> Result<()> {
	isolated(
		"controlled_inverse_u_and_sx_preserve_both_branch_phases",
		|| {
			use quest_compile::language::classical::{FloatWidth, ScalarValue};
			let environment = Environment::builder().build()?;
			let (theta, phi, lambda) = (0.7_f64, -0.4_f64, 0.2_f64);
			let plan = circuit! {
				input float angle_in;
				qubit[2] q;
				h q[0];
				negctrl @ inv @ U(angle_in, ${phi}, ${lambda}) q[0], q[1];
				x q[0];
				negctrl @ inv @ sx q[0], q[1];
				x q[0];
			}?
			.verify()?
			.compile()?;
			let mut prepared = environment.prepare(plan)?;
			expect_eq!(prepared.prepared_static_gates(), 4);
			let mut inputs = RunInputs::default();
			inputs.insert(
				"angle_in",
				quest::ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
			)?;
			let mut state = environment.state_vector(QubitCount::new(2)?)?;
			// The X pair makes the second negative control act on the other
			// branch. OpenQASM U contributes exp(-i theta/2) on control zero.
			let half = theta / 2.0;
			let (s, c) = half.sin_cos();
			let phase = |angle| Complex64::from_polar(1.0, -half - angle);
			let diagonal = Complex64::new(0.5, -0.5);
			let off_diagonal = diagonal.conj();
			for (one, column) in [
				(
					false,
					[phase(0.0) * c, diagonal, -phase(lambda) * s, off_diagonal],
				),
				(
					true,
					[
						phase(phi) * s,
						off_diagonal,
						phase(phi + lambda) * c,
						diagonal,
					],
				),
			] {
				state.init_zero()?;
				if one {
					state.x(1)?;
				}
				let result = prepared.run(&mut state, &inputs)?;
				expect_eq!(result.completed_measurements, 0);
				expect_eq!(result.completed_resets, 0);
				for (row, entry) in column.into_iter().enumerate() {
					let expected = entry * std::f64::consts::FRAC_1_SQRT_2;
					expect_that!((state.amplitude(row)? - expected).norm(), lt(2e-14));
				}
			}
			Ok(())
		},
	)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Bounded complex differences in the native specialization equivalence fixture"
)]
fn immutable_specialization_reuses_dispatch_and_rejects_runtime_rebinding() -> Result<()> {
	isolated(
		"immutable_specialization_reuses_dispatch_and_rejects_runtime_rebinding",
		|| {
			use quest_compile::language::classical::{FloatWidth, ScalarValue};
			let environment = Environment::builder().build()?;
			let source =
				"input float theta; qubit q; output float observed = theta; h q; rx(theta) q;";
			let mut inputs = RunInputs::default();
			inputs.insert(
				"theta",
				quest::ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, -0.7)?),
			)?;
			let mut dynamic = environment.prepare(
				Program::parse(source, "dynamic.qasm")?
					.verify()?
					.compile()?,
			)?;
			let specialized = Program::parse(source, "specialized.qasm")?
				.verify()?
				.specialize(&inputs)?
				.compile()?;
			expect_eq!(specialized.input_specializations().len(), 1);
			let mut fixed = environment.prepare(specialized)?;
			expect_eq!(dynamic.prepared_static_gates(), 1);
			expect_eq!(fixed.prepared_static_gates(), 2);
			let mut expected = environment.state_vector(QubitCount::new(1)?)?;
			let mut actual = environment.state_vector(QubitCount::new(1)?)?;
			let reference = dynamic.run(&mut expected, &inputs)?;
			for _ in 0..3 {
				actual.init_zero()?;
				let output = fixed.run(&mut actual, &RunInputs::default())?;
				expect_eq!(output.outputs, reference.outputs);
				expect_eq!(
					output.completed_measurements,
					reference.completed_measurements
				);
				expect_eq!(output.completed_resets, reference.completed_resets);
				for index in 0..2 {
					expect_that!(
						(actual.amplitude(index)? - expected.amplitude(index)?).norm(),
						lt(2e-14)
					);
				}
			}
			// A supplied value cannot override the immutable specialization. Input
			// admission must reject it before any quantum effect changes the register.
			actual.init_zero()?;
			expect_true!(fixed.run(&mut actual, &inputs).is_err());
			expect_eq!(actual.amplitude(0)?, Complex64::new(1.0, 0.0));
			expect_eq!(actual.amplitude(1)?, Complex64::new(0.0, 0.0));
			expect_eq!(fixed.prepared_static_gates(), 2);
			Ok(())
		},
	)
}

#[gtest]
fn native_preparation_rejects_63_qubits_before_reservation() -> Result<()> {
	isolated(
		"native_preparation_rejects_63_qubits_before_reservation",
		|| {
			let plan = Program::parse("qubit[63] q; h q[62];", "width.qasm")?
				.verify()?
				.compile()?;
			expect_eq!(plan.num_qubits(), 63);
			let environment = Environment::builder().build()?;
			let before = environment.allocated_bytes();
			expect_true!(matches!(
				environment.prepare(plan),
				Err(quest::Error::QubitCount(63))
			));
			expect_eq!(environment.allocated_bytes(), before);
			Ok(())
		},
	)
}

#[gtest]
fn broadcast_and_signed_controls_retain_one_private_decomposition() -> Result<()> {
	isolated(
		"broadcast_and_signed_controls_retain_one_private_decomposition",
		|| {
			let environment = Environment::builder().build()?;
			let plan = circuit! {
				qubit[3] q;
				x q;
				ctrl @ x q[0], q[1];
				negctrl @ x q[1], q[2];
			}?
			.verify()?
			.compile()?;
			let mut prepared = environment.prepare(plan)?;
			let report = prepared.preparation_report();
			expect_eq!(report.static_gates, 5);
			expect_eq!(report.private_decompositions, 1);
			expect_eq!(report.shared_decompositions, 0);
			expect_eq!(report.retained_bytes, environment.allocated_bytes());
			let mut state = environment.state_vector(QubitCount::new(3)?)?;
			prepared.run(&mut state, &RunInputs::default())?;
			expect_eq!(state.amplitude(1)?, Complex64::new(1., 0.));
			Ok(())
		},
	)
}

#[gtest]
fn bound_owners_share_constants_and_keep_one_private_copy_per_miss() -> Result<()> {
	isolated(
		"bound_owners_share_constants_and_keep_one_private_copy_per_miss",
		|| {
			use quest_compile::dispatch_recipe::{
				GateDecomposition, GateRecipeLibrary, RecipeLimits,
			};
			let environment = Environment::builder().build()?;
			let plan = |angle: f64| -> Result<_> {
				Ok(circuit! {
					qubit q;
					x q;
					rz(${angle}) q;
					rz(${angle}) q;
				}?
				.verify()?
				.compile()?)
			};
			let private = environment.prepare(plan(0.25)?)?;
			let bytes = private.preparation_report().retained_bytes;
			expect_eq!(private.preparation_report().private_decompositions, 2);
			drop(private);

			let mut library = GateRecipeLibrary::new(RecipeLimits::new(100, 2, 4096)?);
			let mut first = environment.prepare_with_library(plan(0.25)?, &mut library)?;
			let full_bytes = library.retained_bytes();
			expect_gt!(full_bytes, 0);
			let mut second = environment.prepare_with_library(plan(-0.5)?, &mut library)?;
			expect_eq!(library.len(), 2);
			expect_eq!(library.retained_bytes(), full_bytes);
			let shared = first.preparation_report();
			let mixed = second.preparation_report();
			expect_eq!(shared.shared_decompositions, 2);
			expect_eq!(shared.private_decompositions, 0);
			expect_eq!(mixed.shared_decompositions, 1);
			expect_eq!(mixed.private_decompositions, 1);
			let allocation = GateDecomposition::ALLOCATION_BYTES;
			expect_eq!(bytes.checked_sub(mixed.retained_bytes), Some(allocation));
			expect_eq!(
				mixed.retained_bytes.checked_sub(shared.retained_bytes),
				Some(allocation)
			);
			expect_eq!(
				shared.retained_bytes.checked_add(mixed.retained_bytes),
				Some(environment.allocated_bytes())
			);
			drop(library);

			let mut state = environment.state_vector(QubitCount::new(1)?)?;
			for (owner, angle) in [(&mut second, -0.5), (&mut first, 0.25)] {
				state.init_zero()?;
				owner.run(&mut state, &RunInputs::default())?;
				let actual = state.amplitude(1)?;
				expect_that!(actual.re, near(f64::cos(angle), 1e-14));
				expect_that!(actual.im, near(f64::sin(angle), 1e-14));
			}
			drop(state);
			drop(first);
			expect_eq!(environment.allocated_bytes(), mixed.retained_bytes);
			drop(second);
			expect_eq!(environment.allocated_bytes(), 0);
			Ok(())
		},
	)
}

#[gtest]
fn overlapping_owners_release_only_their_last_shared_action() -> Result<()> {
	isolated(
		"overlapping_owners_release_only_their_last_shared_action",
		|| {
			use quest_compile::dispatch_recipe::{
				GateDecomposition, GateRecipeLibrary, GateRecipeStorage,
			};
			let env = Environment::builder().build()?;
			for reverse in [false, true] {
				let mut library = GateRecipeLibrary::default();
				let mut prepare = |angle: f64| -> Result<_> {
					let plan = circuit! {
						qubit q;
						x q;
						rz(${angle}) q;
					}?
					.verify()?
					.compile()?;
					Ok(env.prepare_with_library(plan, &mut library)?)
				};
				drop(prepare(0.75)?);
				let left = prepare(0.25)?;
				let right = prepare(-0.5)?;
				for owner in [&left, &right] {
					expect_eq!(owner.preparation_report().shared_decompositions, 2);
				}
				expect_eq!(library.len(), 4);
				let storage = library.storage().or_fail()?;
				drop(library);
				let live = |n: usize| {
					n.checked_mul(GateDecomposition::ALLOCATION_BYTES)
						.and_then(|bytes| bytes.checked_add(GateRecipeStorage::ALLOCATION_BYTES))
				};
				expect_eq!(Some(storage.retained_bytes()), live(3));
				let (first, last) = if reverse {
					(right, left)
				} else {
					(left, right)
				};
				drop(first);
				expect_eq!(Some(storage.retained_bytes()), live(2));
				expect_eq!(
					env.allocated_bytes(),
					last.preparation_report().retained_bytes
				);
				drop(last);
				expect_eq!(Some(storage.retained_bytes()), live(0));
				expect_eq!(env.allocated_bytes(), 0);
			}
			Ok(())
		},
	)
}

#[gtest]
fn invalid_inputs_are_rejected_before_effects_or_limits() -> Result<()> {
	isolated(
		"invalid_inputs_are_rejected_before_effects_or_limits",
		|| {
			use quest_compile::language::{
				classical::{ScalarValue, Width},
				vm::RuntimeCause,
			};
			let text = "qubit q; x q; bit sampled = measure q; input int n; output int value = n;";
			let environment = Environment::builder().build()?;
			let mut plan =
				environment.prepare(Program::parse(text, "inputs.qasm")?.verify()?.compile()?)?;
			let mut state = environment.state_vector(QubitCount::new(1)?)?;
			let amplitudes = [Complex64::new(0.5, 0.5), Complex64::new(-0.5, 0.5)];
			let missing = RunInputs::default();
			let mut mistyped = RunInputs::default();
			mistyped.insert(
				"n",
				quest::ClassicalValue::Scalar(ScalarValue::boolean(true)),
			)?;
			let mut extra = RunInputs::default();
			extra.insert(
				"n",
				quest::ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 2)?),
			)?;
			extra.insert(
				"other",
				quest::ClassicalValue::Scalar(ScalarValue::boolean(true)),
			)?;
			quest_sys::set_qu_est_seeds(&[31, 47])?;
			let original_seeds = quest_sys::get_qu_est_seeds()?;
			for inputs in [&missing, &mistyped, &extra] {
				let Err(quest::Error::StructuredExecution(error)) =
					plan.sample_zeroed(quest::Shots::new(2)?, &[99], inputs)
				else {
					return fail!("expected an input rejection before sampling");
				};
				expect_eq!(quest_sys::get_qu_est_seeds()?, original_seeds);
				match &error.cause {
					RuntimeCause::MissingInput(name) | RuntimeCause::InputType(name) => {
						expect_eq!(name, "n");
						expect_true!(inputs.get("other").is_none());
						expect_eq!(
							inputs.get("n").is_none(),
							matches!(error.cause, RuntimeCause::MissingInput(_))
						);
						let diagnostic = error.diagnostic();
						let label = diagnostic.labels.first().or_fail()?;
						let declaration = text.find("input int n").or_fail()?
							..text.find("output int").or_fail()?;
						expect_true!(declaration.contains(&label.span.range().start));
						expect_false!(diagnostic.sources.slice(label.span)?.is_empty());
						expect_eq!(diagnostic.provenance.execution.len(), 1);
					}
					RuntimeCause::UnexpectedInput(name) => {
						expect_eq!(name, "other");
						expect_true!(inputs.get("other").is_some());
					}
					cause => return fail!("wrong cause {cause:?}"),
				}
				for steps in [100, 0] {
					state.init_pure(&amplitudes)?;
					let limits = InterpreterLimits {
						steps,
						..InterpreterLimits::default()
					};
					let Err(quest::Error::StructuredExecution(run_error)) =
						plan.run_with_limits(&mut state, inputs, limits)
					else {
						return fail!("expected an input error");
					};
					expect_eq!(run_error.diagnostic(), error.diagnostic());
					expect_eq!(run_error.completed_measurements, 0);
					expect_eq!(run_error.completed_resets, 0);
					expect_eq!(state.amplitudes(0, 2)?, amplitudes);
				}
			}
			Ok(())
		},
	)
}

#[gtest]
fn resource_failure_blocks_state_use_even_before_the_first_effect() -> Result<()> {
	isolated(
		"resource_failure_blocks_state_use_even_before_the_first_effect",
		|| {
			use quest::{Error::IndeterminateRegister, Outcome};
			use quest_compile::language::vm::RuntimeCause;
			let environment = Environment::builder().build()?;
			let mut prepared =
				environment.prepare(circuit! { qubit[2] q; x q; }?.verify()?.compile()?)?;
			let width = QubitCount::new(2)?;
			let mut state = environment.state_vector(width)?;
			let deployment = state.deployment();
			let inputs = RunInputs::default();
			for limits in [
				InterpreterLimits {
					steps: 0,
					..InterpreterLimits::default()
				},
				InterpreterLimits {
					call_frames: 0,
					..InterpreterLimits::default()
				},
				InterpreterLimits {
					storage_bytes: 0,
					..InterpreterLimits::default()
				},
			] {
				let Err(quest::Error::StructuredExecution(error)) =
					prepared.run_with_limits(&mut state, &inputs, limits)
				else {
					return fail!("expected an exhausted interpreter limit");
				};
				if limits.steps == 0 {
					expect_true!(matches!(error.cause, RuntimeCause::StepLimit));
				} else if limits.call_frames == 0 {
					expect_true!(matches!(error.cause, RuntimeCause::FrameLimit));
				} else {
					expect_true!(matches!(error.cause, RuntimeCause::StorageLimit));
				}
				expect_eq!(state.num_qubits(), width);
				expect_eq!(state.dimension(), 4);
				expect_eq!(state.deployment(), deployment);
				state.optimization_target()?;
				expect_true!(matches!(state.amplitude(0), Err(IndeterminateRegister)));
				expect_true!(matches!(state.amplitudes(0, 4), Err(IndeterminateRegister)));
				expect_true!(matches!(state.snapshot(), Err(IndeterminateRegister)));
				#[cfg(feature = "ndarray")]
				expect_true!(matches!(state.to_ndarray(), Err(IndeterminateRegister)));
				expect_true!(matches!(state.try_clone(), Err(IndeterminateRegister)));
				expect_true!(matches!(state.to_density(), Err(IndeterminateRegister)));
				expect_true!(matches!(
					state.probability(0, Outcome::Zero),
					Err(IndeterminateRegister)
				));
				expect_true!(matches!(
					state.total_probability(),
					Err(IndeterminateRegister)
				));
				expect_true!(matches!(state.measure(0), Err(IndeterminateRegister)));
				for gate in [
					state.x(0),
					state.y(0),
					state.z(0),
					state.h(0),
					state.cx(0, 1),
				] {
					expect_true!(matches!(gate, Err(IndeterminateRegister)));
				}
				expect_true!(matches!(
					prepared.run(&mut state, &inputs),
					Err(IndeterminateRegister)
				));
				state.init_plus()?;
				expect_that!(state.amplitude(0)?.re, near(0.5, 1e-14));
			}
			Ok(())
		},
	)
}

#[gtest]
fn failed_assertion_blocks_density_edits_until_successful_initialization() -> Result<()> {
	isolated(
		"failed_assertion_blocks_density_edits_until_successful_initialization",
		|| {
			use quest::{Error::IndeterminateRegister, Probability};
			use quest_compile::language::{
				classical::{ScalarValue, Width},
				vm::RuntimeCause,
			};
			let source = "input int step; qubit q; h q; for int i in [0:step:1] { x q; }";
			let environment = Environment::builder().build()?;
			let mut prepared =
				environment.prepare(Program::parse(source, "range.qasm")?.verify()?.compile()?)?;
			let mut density = environment.density_matrix(QubitCount::new(1)?)?;
			let mut inputs = RunInputs::default();
			inputs.insert(
				"step",
				quest::ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 0)?),
			)?;
			let Err(quest::Error::StructuredExecution(error)) = prepared.run(&mut density, &inputs)
			else {
				return fail!("expected a zero range step to fail");
			};
			expect_true!(
				matches!(&error.cause, RuntimeCause::Assertion(message) if message.contains("step"))
			);
			let identity = faer::Mat::<Complex64>::identity(2, 2);
			expect_true!(matches!(density.entry(0, 0), Err(IndeterminateRegister)));
			expect_true!(matches!(
				density.write_block(0, 0, identity.as_ref()),
				Err(IndeterminateRegister)
			));
			expect_true!(matches!(density.snapshot(), Err(IndeterminateRegister)));
			expect_true!(matches!(
				density.dephase(0, Probability::new(0.25)?),
				Err(IndeterminateRegister)
			));
			expect_true!(matches!(density.try_clone(), Err(IndeterminateRegister)));
			expect_true!(density.init_pure(&[]).is_err());
			expect_true!(matches!(
				density.total_probability(),
				Err(IndeterminateRegister)
			));
			density.init_pure(&[Complex64::new(0., 0.), Complex64::new(0., 1.)])?;
			expect_eq!(density.entry(1, 1)?, Complex64::new(1., 0.));
			expect_eq!(density.total_probability()?, 1.0);
			Ok(())
		},
	)
}
