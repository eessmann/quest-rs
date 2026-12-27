use googletest::{Result, prelude::*};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::*;

fn options(width: usize, approximation: ApproximationMode) -> quest_compile::Result<TargetOptions> {
	let target = OptimizationTarget::once(
		DeploymentSnapshot::new(
			DeploymentKind::StateVector,
			width,
			false,
			false,
			false,
			0,
			1,
			1 << width,
		)?,
		CostProfile::NativeV2(NativeWeights::default()),
	)?;
	Ok(TargetOptions::default_for(target).with_approximation(approximation))
}

#[gtest]
fn structured_pipeline_runs_exact_cleanup_before_terminal_fusion() -> Result<()> {
	let program =
		Program::<Constructed>::parse("qubit q; h q; h q;", "pipeline.qasm")?.compile()?;
	let outcome =
		TargetOptimizer::from_executable(program, options(1, ApproximationMode::Disabled)?)?
			.optimize()?;
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	expect_eq!(outcome.fused_window_count(), 0);
	expect_true!(outcome.as_target_plan().ssa.blocks().iter().all(|block| {
		block.instructions.iter().all(|item| {
			!matches!(
				item.kind,
				language::ssa::InstructionKind::Gate { .. }
					| language::ssa::InstructionKind::Call { .. }
			)
		})
	}));
	Ok(())
}

#[gtest]
fn structured_clifford_search_keeps_exact_cleanup_and_skips_numerical_fusion() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q; h q; x q;", "clifford.qasm")?
		.compile()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let opts = TargetOptions::default_for(OptimizationTarget::once(
		deployment,
		CostProfile::CliffordTV2,
	)?);
	let outcome = TargetOptimizer::from_executable(program, opts)?.optimize()?;
	expect_eq!(outcome.stop_reason(), StopReason::Complete);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	let gates = outcome
		.as_target_plan()
		.ssa
		.blocks()
		.iter()
		.flat_map(|block| &block.instructions)
		.filter_map(|item| match item.kind {
			language::ssa::InstructionKind::Gate { gate, .. } => Some(gate),
			_ => None,
		})
		.collect::<Vec<_>>();
	expect_eq!(gates, [language::GateKind::H, language::GateKind::X]);
	Ok(())
}

#[gtest]
fn structured_pipeline_scopes_fusion_to_the_selected_target_program() -> Result<()> {
	for source in [
		"qubit q; h q; x q;",
		"qubit q; h q; h q; barrier q; h q; x q;",
	] {
		let program = Program::<Constructed>::parse(source, "mixed.qasm")?.compile()?;
		let snapshot = program.ssa().snapshot();
		let outcome =
			TargetOptimizer::from_executable(program, options(1, ApproximationMode::Disabled)?)?
				.optimize()?;
		expect_eq!(
			outcome.source_snapshot_id(),
			OptimizerSnapshot::Structured(snapshot)
		);
		expect_eq!(outcome.claim().kind(), PassClaim::NumericalRounding);
		expect_eq!(
			outcome.claim().output(),
			OptimizerSnapshot::Target(outcome.snapshot_id())
		);
		expect_eq!(outcome.fused_window_count(), 1);
	}
	Ok(())
}

#[gtest]
fn structured_pipeline_compares_branch_blocks_without_frequency_assumptions() -> Result<()> {
	let program = Program::<Constructed>::parse(
		"input bool flag; qubit q; if (flag) { h q; h q; } else { x q; }",
		"branches.qasm",
	)?
	.compile()?;
	let outcome =
		TargetOptimizer::from_executable(program, options(1, ApproximationMode::Disabled)?)?
			.optimize()?;
	expect_true!(
		outcome
			.as_target_plan()
			.ssa
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.all(|item| !matches!(
				item.kind,
				language::ssa::InstructionKind::Gate {
					gate: language::GateKind::H,
					..
				}
			))
	);
	Ok(())
}

#[gtest]
fn structured_pipeline_declines_unknown_mpi_communication() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "mpi.qasm")?.compile()?;
	let opts = TargetOptions::default_for(OptimizationTarget::once(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, true, false, 0, 2, 1)?,
		CostProfile::NativeV2(NativeWeights::default()),
	)?);
	let optimizer = TargetOptimizer::from_executable(program.clone(), opts)?;
	let admitted = optimizer.ledger().usage();
	let outcome = optimizer.optimize()?;
	expect_true!(
		outcome
			.report()
			.skipped_stages()
			.contains(&TargetSkippedStage::UnknownCommunication)
	);
	expect_eq!(outcome.fused_window_count(), 0);

	// At exactly the work needed to admit the input, local cleanup must
	// stop. The distributed target skips cleanup and Clifford+T skips fusion.
	let limits = OptimizationLimits::new(admitted.work, OptimizationLimits::default().max_bytes())?;
	let local = options(1, ApproximationMode::Disabled)?
		.target()
		.deployment();
	for (deployment, expected) in [
		(local, StopReason::WorkLimit),
		(outcome.deployment(), StopReason::Complete),
	] {
		let target = OptimizationTarget::once(deployment, CostProfile::CliffordTV2)?;
		let opts = TargetOptions::default_for(target).with_limits(limits);
		let publication = TargetOptimizer::from_executable(program.clone(), opts)?.optimize()?;
		expect_eq!(publication.stop_reason(), expected);
		expect_eq!(publication.claim().kind(), PassClaim::Unchanged);
		expect_eq!(
			publication.as_target_plan().ssa.snapshot(),
			program.ssa().snapshot()
		);
		expect_eq!(
			publication
				.report()
				.skipped_stages()
				.contains(&TargetSkippedStage::UnknownCommunication),
			deployment.distributed()
		);
		let ledger = publication.ledger().clone();
		expect_eq!(ledger.usage().work, admitted.work);
		expect_ge!(ledger.usage().retained_bytes, admitted.retained_bytes);
		drop(publication);
		expect_eq!(ledger.usage().retained_bytes, 0);
	}
	Ok(())
}

#[gtest]
fn structured_pipeline_rejects_wrong_deployment_before_resource_fallback() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "width.qasm")?.compile()?;
	let result =
		TargetOptimizer::from_executable(program, options(2, ApproximationMode::Disabled)?);
	expect_true!(matches!(
		result,
		Err(Error::Budget("optimizer target width"))
	));
	Ok(())
}

#[gtest]
fn global_approximation_rejected_on_structured_target_admission() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "global.qasm")?.compile()?;
	let mode = ApproximationMode::global(RBig::from_parts_signed(1.into(), 100.into()))?;
	expect_true!(TargetOptimizer::from_executable(program, options(1, mode)?).is_err());
	Ok(())
}

#[gtest]
fn user_gate_bodies_stay_symbolic_for_inverse_and_negative_power() -> Result<()> {
	let program = Program::<Constructed>::parse(
		"gate pair q { h q; x q; } qubit q; inv @ pair q; pow(-2) @ pair q;",
		"gate.qasm",
	)?
	.compile()?;
	let outcome =
		TargetOptimizer::from_executable(program, options(1, ApproximationMode::Disabled)?)?
			.optimize()?;
	expect_eq!(outcome.fused_window_count(), 0);
	expect_true!(outcome.as_target_plan().oracles.is_empty());
	Ok(())
}

#[gtest]
fn mixed_parameter_bodies_fuse_and_dynamic_windows_stay_separate() -> Result<()> {
	let program = Program::<Constructed>::parse(
		"def pair(qubit a) { h a; x a; } qubit q; pair(q);",
		"mixed.qasm",
	)?
	.compile()?;
	let outcome =
		TargetOptimizer::from_executable(program, options(1, ApproximationMode::Disabled)?)?
			.optimize()?;
	expect_eq!(outcome.fused_window_count(), 1);
	expect_eq!(outcome.as_target_plan().oracles.len(), 1);
	let program =
		Program::<Constructed>::parse("qubit[2] q; input int i; h q[i]; x q[i];", "dynamic.qasm")?
			.compile()?;
	let outcome =
		TargetOptimizer::from_executable(program, options(2, ApproximationMode::Disabled)?)?
			.optimize()?;
	expect_eq!(outcome.fused_window_count(), 0);
	Ok(())
}

#[gtest]
fn target_program_releases_all_ledger_leases_on_drop() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "lease.qasm")?.compile()?;
	let outcome =
		TargetOptimizer::from_executable(program, options(1, ApproximationMode::Disabled)?)?
			.optimize()?;
	expect_eq!(outcome.fused_window_count(), 1);
	let ledger = outcome.ledger().clone();
	let usage = ledger.usage();
	expect_gt!(usage.retained_bytes, 0);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	expect_eq!(ledger.usage().work, usage.work);
	Ok(())
}

#[gtest]
fn target_program_reports_configured_matrix_skip() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "limit.qasm")?.compile()?;
	let opts = options(1, ApproximationMode::Disabled)?.with_terminal(TerminalOptions::new(
		64,
		1,
		32,
		383,
		64 * 1024 * 1024,
	)?);
	let outcome = TargetOptimizer::from_executable(program, opts)?.optimize()?;
	expect_eq!(outcome.report().status(), TerminalStatus::Complete);
	expect_eq!(outcome.fused_window_count(), 0);
	expect_eq!(
		outcome.report().fusion_status(),
		Some(FusionStatus::MatrixBytes)
	);
	Ok(())
}
