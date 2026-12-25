//! Spec #104 `QuEST` native runtime seam tests: finalized `Preparable` types,
//! `DeploymentMismatch` enforcement, dead reachable-resource exclusion, and
//! end-to-end portable -> target -> native execution.
use googletest::{Result, prelude::*};
use quest::{
	Angle, Complex64, Control, ControlState, CostProfile, DeploymentKind, DeploymentSnapshot,
	Environment, Error, FusionOptions, Gate, MatrixPolicy, NativeWeights, NumericalOperator,
	NumericalPasses, OptimizationTarget, PortableOptimize, Program, QuantumRegionBuilder,
	QubitCount, RunInputs, TargetOptimize,
};

fn isolated(name: &str, body: impl FnOnce() -> Result<()>) -> Result<()> {
	if std::env::var("QUEST_PORTABLE_TARGET_TEST").as_deref() == Ok(name) {
		return body();
	}
	let status = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env("QUEST_PORTABLE_TARGET_TEST", name)
		.status()?;
	expect_true!(status.success());
	Ok(())
}

#[gtest]
fn prepares_all_four_finalized_types_with_strict_accessors() -> Result<()> {
	isolated(
		"prepares_all_four_finalized_types_with_strict_accessors",
		|| {
			let env = Environment::builder().build()?;
			let mut reg = env.state_vector(QubitCount::new(1)?)?;
			let target =
				reg.optimization_target_with(1, CostProfile::NativeV2(NativeWeights::default()))?;

			// 1. Portable Program<Executable>
			let mut b1 = QuantumRegionBuilder::new(1, 0)?;
			b1.gate(Gate::H, &[b1.qubit(0)?], &[])?;
			let exec = Program::from_bound_region(b1.finish()?.bind(&[])?)?.compile()?;
			let p_exec = env.prepare(exec.clone())?;
			expect_true!(p_exec.portable_plan().is_some());
			expect_true!(p_exec.target_deployment().is_none());
			expect_true!(p_exec.claim().is_none());

			// 2. TargetProgram
			let target_prog = exec.optimize_for(&target)?;
			let p_tprog = env.prepare(target_prog)?;
			expect_true!(p_tprog.portable_plan().is_none());
			expect_eq!(p_tprog.target_deployment(), Some(target.deployment()));
			expect_true!(p_tprog.claim().is_some());

			// 3. TargetRegion
			let mut b2 = QuantumRegionBuilder::new(1, 0)?;
			let q = b2.qubit(0)?;
			b2.gate(Gate::H, &[q], &[])?;
			b2.gate(Gate::X, &[q], &[])?;
			let target_reg = b2.finish()?.bind(&[])?.optimize_for(&target)?;
			let p_treg = env.prepare(target_reg)?;
			expect_true!(p_treg.portable_plan().is_none());
			expect_eq!(p_treg.target_deployment(), Some(target.deployment()));
			expect_true!(p_treg.claim().is_some());

			// 4. FusedRegion
			let mut b3 = QuantumRegionBuilder::new(1, 0)?;
			let q = b3.qubit(0)?;
			b3.gate(Gate::H, &[q], &[])?;
			b3.gate(Gate::X, &[q], &[])?;
			let (fused, _) = b3.finish()?.bind(&[])?.fuse(FusionOptions::default())?;
			let p_fused = env.prepare(fused)?;
			expect_true!(p_fused.portable_plan().is_none());
			expect_true!(p_fused.target_deployment().is_none());
			expect_true!(p_fused.claim().is_none());

			// Run check on register.
			reg.init_zero()?;
			let _ = (p_exec, p_tprog, p_treg, p_fused);
			Ok(())
		},
	)
}

#[gtest]
fn deployment_mismatch_rejected_before_allocation_and_on_wrong_register() -> Result<()> {
	isolated(
		"deployment_mismatch_rejected_before_allocation_and_on_wrong_register",
		|| {
			let env = Environment::builder().build()?;
			let mut b = QuantumRegionBuilder::new(1, 0)?;
			b.gate(Gate::H, &[b.qubit(0)?], &[])?;
			let bound = b.finish()?.bind(&[])?;

			// Distributed target on local environment -> DeploymentMismatch before native alloc.
			let dist = DeploymentSnapshot::new(
				DeploymentKind::StateVector,
				1,
				false,
				true,
				false,
				0,
				2,
				1,
			)?;
			let dist_target = OptimizationTarget::once(dist, CostProfile::CliffordTV2)?;
			let dist_pub = bound.clone().optimize_for(&dist_target)?;
			expect_true!(matches!(
				env.prepare(dist_pub),
				Err(Error::DeploymentMismatch { .. })
			));
			expect_eq!(env.allocated_bytes(), 0);

			// State-vector target prepared locally, then executed on density matrix -> DeploymentMismatch.
			let sv_reg = env.state_vector(QubitCount::new(1)?)?;
			let sv_target = sv_reg.optimization_target()?;
			let sv_pub = bound.optimize_for(&sv_target)?;
			let mut prepared = env.prepare(sv_pub)?;
			let mut dm_reg = env.density_matrix(QubitCount::new(1)?)?;
			expect_true!(matches!(
				prepared.run(&mut dm_reg, &RunInputs::default()),
				Err(Error::DeploymentMismatch { .. })
			));
			Ok(())
		},
	)
}

#[gtest]
fn dead_reset_is_excluded_and_channel_requires_density_deployment() -> Result<()> {
	isolated(
		"dead_reset_is_excluded_and_channel_requires_density_deployment",
		|| {
			let env = Environment::builder().build()?;
			let base_exec = Program::parse("qubit q; h q;", "base.qasm")?
				.verify()?
				.compile()?;
			let dead_reset_exec = Program::parse(
				"def dead_reset(qubit q) { reset q; } qubit q; h q;",
				"dead_reset.qasm",
			)?
			.verify()?
			.compile()?;
			let live_reset_exec = Program::parse("qubit q; reset q; h q;", "live_reset.qasm")?
				.verify()?
				.compile()?;
			expect_false!(dead_reset_exec.ssa().reachable_reset());
			expect_true!(live_reset_exec.ssa().reachable_reset());
			let base_rep = env.prepare(base_exec)?.preparation_report();
			let dead_rep = env.prepare(dead_reset_exec)?.preparation_report();
			let live_rep = env.prepare(live_reset_exec)?.preparation_report();
			// Dead reset allocates no reset channel, matching the reset-free baseline.
			expect_eq!(dead_rep.matrix_variants, base_rep.matrix_variants);
			expect_lt!(dead_rep.retained_bytes, live_rep.retained_bytes);

			let kraus = NumericalOperator::from_view(
				faer::Mat::from_fn(2, 2, |r, c| Complex64::from(f64::from(r == c))),
				MatrixPolicy::default(),
			)?;
			let mut builder = quest::ProgramBuilder::new()?;
			let q = builder.qubit("q", 1)?;
			let zero = builder.integer::<64>(0)?;
			let q0 = builder.index(&q, &zero)?;
			builder.channel(vec![kraus], &[q0], 1e-12, MatrixPolicy::default())?;
			let ch_exec = builder.finish()?.verify()?.compile()?;
			let sv = env.state_vector(QubitCount::new(1)?)?;
			let dm = env.density_matrix(QubitCount::new(1)?)?;
			expect_true!(
				ch_exec
					.clone()
					.optimize_for(&sv.optimization_target()?)
					.is_err()
			);
			let dm_target_prog = ch_exec.optimize_for(&dm.optimization_target()?)?;
			let _prepared = env.prepare(dm_target_prog)?;
			Ok(())
		},
	)
}

#[gtest]
fn end_to_end_controlled_rotation_portable_target_native_matches_baseline() -> Result<()> {
	isolated(
		"end_to_end_controlled_rotation_portable_target_native_matches_baseline",
		|| {
			let env = Environment::builder().build()?;
			let mut reg = env.state_vector(QubitCount::new(2)?)?;
			let mut baseline_reg = env.state_vector(QubitCount::new(2)?)?;
			let target =
				reg.optimization_target_with(1, CostProfile::NativeV2(NativeWeights::default()))?;

			let mut builder = QuantumRegionBuilder::new(2, 0)?;
			let q0 = builder.qubit(0)?;
			let q1 = builder.qubit(1)?;
			let theta = builder.parameter("theta")?;
			builder.gate(Gate::H, &[q0], &[])?;
			builder.gate(Gate::H, &[q0], &[])?;
			builder.gate(Gate::X, &[q0], &[])?;
			builder.gate(
				Gate::Rz(Angle::parameter(theta)?),
				&[q1],
				&[Control::new(q0, ControlState::One)],
			)?;
			let original = builder.finish()?;
			let portable = original.clone().optimize_portable()?;
			let bound_opt = portable.into_value().bind(&[(theta, 0.37)])?;
			let target_reg = bound_opt.optimize_for(&target)?;

			let mut base_exec = env.prepare(
				Program::from_bound_region(original.bind(&[(theta, 0.37)])?)?.compile()?,
			)?;
			let mut opt_exec = env.prepare(target_reg)?;

			reg.init_plus()?;
			baseline_reg.init_plus()?;
			base_exec.run(&mut baseline_reg, &RunInputs::default())?;
			opt_exec.run(&mut reg, &RunInputs::default())?;
			for idx in 0..4 {
				expect_lt!(
					std::ops::Sub::sub(reg.amplitude(idx)?, baseline_reg.amplitude(idx)?).norm(),
					1e-12
				);
			}
			Ok(())
		},
	)
}
