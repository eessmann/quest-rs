use googletest::{Result, prelude::*};
use quest::{Complex64, Environment, Program, QubitCount, RunInputs, StructuredQuantumOptions};

fn isolated(name: &str, body: impl FnOnce() -> Result<()>) -> Result<()> {
	if std::env::var("QUEST_STRUCTURED_OPT_TEST").as_deref() == Ok(name) {
		return body();
	}
	let status = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env("QUEST_STRUCTURED_OPT_TEST", name)
		.status()?;
	expect_true!(status.success());
	Ok(())
}
fn initial(width: usize, input: usize) -> Result<Vec<Complex64>> {
	let size = 1usize
		.checked_shl(u32::try_from(width)?)
		.ok_or_else(|| std::io::Error::other("fixture width"))?;
	let mut values = vec![Complex64::new(0.0, 0.0); size];
	if input < size {
		*values
			.get_mut(input)
			.ok_or_else(|| std::io::Error::other("fixture input"))? = Complex64::new(1.0, 0.0);
	} else {
		*values
			.first_mut()
			.ok_or_else(|| std::io::Error::other("fixture first"))? =
			Complex64::new(1.0 / 2.0f64.sqrt(), 0.0);
		*values
			.last_mut()
			.ok_or_else(|| std::io::Error::other("fixture last"))? =
			Complex64::new(0.0, 1.0 / 2.0f64.sqrt());
	}
	Ok(values)
}
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent finite complex residuals are explicitly bounded at2e-13"
)]
fn compare(environment: &Environment, width: usize, source: &str, count: usize) -> Result<()> {
	let original = Program::parse(source, "native-differential.qasm")?.verify()?;
	let (optimized, report) = original
		.clone()
		.optimize_quantum(StructuredQuantumOptions::default())?;
	expect_gt!(report.before_gates, report.after_gates);
	let mut before = environment.prepare(original.compile()?)?;
	let mut after = environment.prepare(optimized.compile()?)?;
	let mut state_before = environment.state_vector(QubitCount::new(width)?)?;
	let mut state_after = environment.state_vector(QubitCount::new(width)?)?;
	let mut density_before = environment.density_matrix(QubitCount::new(width)?)?;
	let mut density_after = environment.density_matrix(QubitCount::new(width)?)?;
	for input in 0..count {
		let values = initial(width, input)?;
		state_before.init_pure(&values)?;
		state_after.init_pure(&values)?;
		density_before.init_pure(&values)?;
		density_after.init_pure(&values)?;
		let before_output = before.run(&mut state_before, &RunInputs::default())?;
		let after_output = after.run(&mut state_after, &RunInputs::default())?;
		expect_eq!(before_output.outputs, after_output.outputs);
		let before_output = before.run(&mut density_before, &RunInputs::default())?;
		let after_output = after.run(&mut density_after, &RunInputs::default())?;
		expect_eq!(before_output.outputs, after_output.outputs);
		for row in 0..values.len() {
			expect_lt!(
				(state_before.amplitude(row)? - state_after.amplitude(row)?).norm(),
				2e-13
			);
			for column in 0..values.len() {
				expect_lt!(
					(density_before.entry(row, column)? - density_after.entry(row, column)?).norm(),
					2e-13
				);
			}
		}
	}
	Ok(())
}
#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Normalized two-qubit amplitudes and their differences are bounded"
)]
fn loaded_sparse_synthesis_preserves_phase_and_seeded_measurements() -> Result<()> {
	isolated(
		"loaded_sparse_synthesis_preserves_phase_and_seeded_measurements",
		|| {
			use quest_compile::{
				Angle, ArtifactLimits, Gate, NativeSynthesis, QuantumRegionBuilder,
				certified::Limits, prelude::*,
			};
			let mut builder = QuantumRegionBuilder::new(2, 1)?;
			builder.gate(Gate::Id, &[builder.qubit(0)?], &[])?;
			builder.gate(Gate::Rz(Angle::pi(1, 2)?), &[builder.qubit(0)?], &[])?;
			builder.measure(builder.qubit(1)?, builder.bit(0)?)?;
			let (sparse, _) = builder.finish()?.optimize_exact()?;
			let (region, report) = sparse.synthesize_rotations(
				&NativeSynthesis::default(),
				0.1,
				23,
				Limits::default(),
			)?;
			verify_eq!(report.rotations.len(), 1)?;
			let limits = ArtifactLimits::default();
			let encoded = Program::from_region(region, &[])?
				.compile()?
				.export_compiled(limits)?;
			let loaded = Program::load_compiled(&encoded, limits)?;
			let source = loaded.artifact_sources().first().or_fail()?;
			verify_eq!(source.certificates.len(), 1)?;
			verify_gt!(source.next_occurrence, source.source_count)?;
			verify_true!(source.occurrences.iter().all(|item| item.index != 0))?;

			let env = Environment::builder().build()?;
			let mut prepared = env.prepare(loaded)?;
			let mut direct = env.state_vector(QubitCount::new(2)?)?;
			let mut replay = env.state_vector(QubitCount::new(2)?)?;
			// Rz(π/2) on the low qubit of |++⟩ multiplies its two
			// sectors by exp(−iπ/4) and exp(iπ/4), respectively.
			let a = Complex64::from_polar(0.5, -std::f64::consts::FRAC_PI_4);
			for seed in 1..=8 {
				direct.init_pure(&[a, a.conj(), a, a.conj()])?;
				quest_sys::set_qu_est_seeds(&[seed]).or_fail()?;
				let expected = direct.measure(1)?.as_bool();
				replay.init_plus()?;
				quest_sys::set_qu_est_seeds(&[seed]).or_fail()?;
				let run = prepared.run(&mut replay, &RunInputs::default())?;
				expect_eq!(
					run.outputs["c0"].as_scalar().or_fail()?.raw_bits()?,
					u64::from(expected)
				);
				for basis in 0..4 {
					expect_lt!(
						(replay.amplitude(basis)? - direct.amplitude(basis)?).norm(),
						1e-12
					);
				}
			}
			Ok(())
		},
	)
}

#[gtest]
fn exact_structured_optimization_preserves_native_state_density_and_observations() -> Result<()> {
	isolated(
		"exact_structured_optimization_preserves_native_state_density_and_observations",
		|| {
			let environment = Environment::builder().build().or_fail()?;
			compare(
				&environment,
				3,
				"qubit[3] q; output int i=0; while(i<3) { h q[0]; x q[2]; h q[0]; cx q[0],q[1]; cx q[0],q[1]; negctrl @ y q[1],q[2]; negctrl @ y q[1],q[2]; i+=1; }",
				9,
			)?;
			compare(
				&environment,
				1,
				&format!("qubit q; {}", "x q; t q; x q; t q; ".repeat(9)),
				3,
			)?;
			compare(
				&environment,
				2,
				"qubit[2] q; h q[0]; h q[0]; x q[0]; output bit b=measure q[0]; if(bool(b)) { x q[1]; x q[1]; } reset q[0];",
				1,
			)?;
			Ok(())
		},
	)
}

#[gtest]
fn terminal_structured_fusion_preserves_full_native_state_and_density_operators() -> Result<()> {
	isolated(
		"terminal_structured_fusion_preserves_full_native_state_and_density_operators",
		|| {
			use quest_compile::{
				ApproximationMode, CostProfile, OptimizationLimits, OptimizationTarget,
				TargetOptimize, TargetOptions, TerminalOptions,
			};
			let environment = Environment::builder().build()?;
			let mut a = environment.state_vector(QubitCount::new(2)?)?;
			let mut b = environment.state_vector(QubitCount::new(2)?)?;
			let mut da = environment.density_matrix(QubitCount::new(2)?)?;
			let mut db = environment.density_matrix(QubitCount::new(2)?)?;
			let source = "def mixed(qubit a, qubit b) { h a; negctrl @ x a,b; t b; } gate pair a { h a; t a; } qubit[2] q; mixed(q[1],q[0]); inv @ pair q[0]; pow(-2) @ pair q[1]; h q[0]; x q[0];";
			let original = Program::parse(source, "terminal-native.qasm")?.verify()?;
			let options = TargetOptions::new(
				OptimizationTarget::once(
					a.deployment().compiler_snapshot()?,
					CostProfile::NativeV2(quest::NativeWeights::default()),
				)?,
				OptimizationLimits::default(),
				ApproximationMode::Disabled,
				TerminalOptions::default(),
			);
			let dm_options = TargetOptions::new(
				OptimizationTarget::once(
					da.deployment().compiler_snapshot()?,
					CostProfile::NativeV2(quest::NativeWeights::default()),
				)?,
				OptimizationLimits::default(),
				ApproximationMode::Disabled,
				TerminalOptions::default(),
			);
			let exec = original.compile()?;
			let sv_outcome = exec.clone().optimize_for_with(options)?;
			let dm_outcome = exec.clone().optimize_for_with(dm_options)?;
			expect_ge!(sv_outcome.report().fused_windows(), 2);
			expect_ge!(dm_outcome.report().fused_windows(), 2);
			let mut before = environment.prepare(exec)?;
			let mut after_sv = environment.prepare(sv_outcome)?;
			let mut after_dm = environment.prepare(dm_outcome)?;
			for input in 0..5 {
				let values = initial(2, input)?;
				a.init_pure(&values)?;
				b.init_pure(&values)?;
				da.init_pure(&values)?;
				db.init_pure(&values)?;
				before.run(&mut a, &RunInputs::default())?;
				after_sv.run(&mut b, &RunInputs::default())?;
				before.run(&mut da, &RunInputs::default())?;
				after_dm.run(&mut db, &RunInputs::default())?;
				for row in 0..4 {
					expect_lt!(
						std::ops::Sub::sub(a.amplitude(row)?, b.amplitude(row)?).norm(),
						2e-13
					);
					for col in 0..4 {
						expect_lt!(
							std::ops::Sub::sub(da.entry(row, col)?, db.entry(row, col)?).norm(),
							2e-13
						);
					}
				}
			}
			Ok(())
		},
	)
}

#[gtest]
fn optimization_preserves_first_failure_and_later_seeded_samples() -> Result<()> {
	isolated(
		"optimization_preserves_first_failure_and_later_seeded_samples",
		|| {
			use quest_compile::language::{
				classical::{ScalarValue, ValueError, Width},
				vm::RuntimeCause,
			};
			let source = "
			input int target;
			qubit[2] q;
			x q[0]; x q[0]; h q;
			bit observed = measure q[0];
			reset q[1];
			x q[target];
			int quotient = 1 / (target - 2);
			bit later = measure q[1];";
			let verified = Program::parse(source, "first-failure.qasm")?.verify()?;
			let (optimized, report) = verified
				.clone()
				.optimize_quantum(StructuredQuantumOptions::default())?;
			verify_gt!(report.before_gates, report.after_gates)?;
			let environment = Environment::builder().build()?;
			let mut inputs = RunInputs::default();
			inputs.insert(
				"target",
				quest::ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 2)?),
			)?;
			let width = QubitCount::new(2)?;
			let mut state = environment.state_vector(width)?;
			let mut observer = environment.prepare(
				Program::parse(
					"qubit[2] q; h q; output bit[2] sample = measure q;",
					"later.qasm",
				)?
				.verify()?
				.compile()?,
			)?;
			let mut samples_after = |program: Program<quest::Verified>| -> Result<Vec<u64>> {
				let mut prepared = environment.prepare(program.compile()?)?;
				state.init_zero()?;
				quest_sys::set_qu_est_seeds(&[31, 47])?;
				let error = match prepared.run(&mut state, &inputs) {
					Err(quest::Error::StructuredExecution(error)) => Some(error),
					_ => None,
				}
				.or_fail()?;
				expect_true!(matches!(
					error.cause,
					RuntimeCause::Value(ValueError::Index {
						index: 2,
						length: 2
					})
				));
				expect_eq!(error.completed_measurements, 1);
				expect_eq!(error.completed_resets, 1);
				let diagnostic = error.diagnostic();
				let label = diagnostic.labels.first().or_fail()?;
				expect_eq!(
					label.span.range().start,
					source.find("x q[target]").or_fail()?
				);
				expect_true!(matches!(
					state.snapshot(),
					Err(quest::Error::IndeterminateRegister)
				));
				state.accept_indeterminate_state();
				// Acceptance permits inspection but promises no particular amplitudes.
				let _snapshot = state.snapshot()?;
				// Keep drawing from the failed run's stream, without reseeding.
				let mut samples = Vec::new();
				for _ in 0..32 {
					state.init_zero()?;
					let run = observer.run(&mut state, &RunInputs::default())?;
					samples.push(run.outputs["sample"].as_scalar().or_fail()?.raw_bits()?);
				}
				Ok(samples)
			};
			let original = samples_after(verified)?;
			expect_true!(original.windows(2).any(|pair| pair[0] != pair[1]));
			expect_eq!(samples_after(optimized)?, original);
			Ok(())
		},
	)
}
