use googletest::{Result, prelude::*};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::*;

#[gtest]
fn structured_pipeline_runs_exact_cleanup_before_terminal_fusion() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "pipeline.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let outcome = program.optimize_structured(
		&options(1, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(
		outcome.report().claim().input(),
		OptimizerSnapshot::Structured(snapshot)
	);
	expect_eq!(
		outcome.report().claim().output(),
		OptimizerSnapshot::Structured(outcome.program().ssa().snapshot())
	);
	expect_eq!(outcome.report().claim().kind(), PassClaim::ExactAlgebra);
	expect_true!(outcome.report().flow_usage().is_some());
	expect_true!(outcome.report().exact_report().is_some());
	expect_eq!(
		outcome
			.report()
			.terminal_report()
			.map(StructuredTerminalReport::fused_windows),
		Some(0)
	);
	expect_true!(outcome.program().ssa().blocks().iter().all(|block| {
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
	// Two adjacent gates survive exact cleanup, leaving a possible native fusion.
	let program =
		Program::<Constructed>::parse("qubit q; h q; h q; h q; x q;", "clifford.qasm")?.verify()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::CliffordTV2)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let outcome =
		Optimizer::from_verified_structured(program, options)?.search(BeamOptions::default())?;
	expect_eq!(outcome.stop_reason(), StopReason::Complete);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	let OptimizerInput::VerifiedStructured(published) = outcome.into_input() else {
		return Err(Error::InvalidId.into());
	};
	let gates = published
		.ssa()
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
fn structured_beam_scopes_fusion_to_the_selected_executable() -> Result<()> {
	for source in [
		"qubit q; h q; x q;",
		"qubit q; h q; h q; barrier q; h q; x q;",
	] {
		let program = Program::<Constructed>::parse(source, "mixed.qasm")?.verify()?;
		let snapshot = program.ssa().snapshot();
		let outcome =
			Optimizer::from_verified_structured(program, options(1, ApproximationMode::Disabled)?)?
				.search(BeamOptions::default())?;
		let claim = *outcome.claim();
		expect_eq!(claim.input(), OptimizerSnapshot::Structured(snapshot));
		expect_eq!(claim.kind(), PassClaim::NumericalRounding);
		let report = outcome.search_report().ok_or(Error::InvalidId)?;
		let steps = report.selected_steps();
		if source.contains("barrier") {
			let [exact, terminal] = steps else {
				return fail!("expected two selected changes");
			};
			expect_eq!(exact.kind(), PassClaim::ExactAlgebra);
			expect_eq!(exact.output(), terminal.input());
		} else {
			expect_eq!(steps.len(), 1);
		}
		let OptimizerInput::VerifiedStructured(program) = outcome.into_input() else {
			return fail!("expected structured publication");
		};
		expect_eq!(
			claim.output(),
			OptimizerSnapshot::Structured(program.ssa().snapshot())
		);
	}
	Ok(())
}

#[gtest]
fn structured_pipeline_exhaustion_retains_original_publication() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "pipeline.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	// Exhaustion before and during the SSA analysis must both identify work.
	let admitted = quest_compile::Optimizer::from_verified_structured(
		program.clone(),
		options(1, ApproximationMode::Disabled)?,
	)?
	.ledger()
	.usage()
	.work;
	for work in [admitted, admitted.saturating_add(1)] {
		let ledger = BudgetLedger::new(OptimizationLimits::new(work, 256 * 1024 * 1024)?);
		let outcome = program
			.clone()
			.optimize_structured(&options(1, ApproximationMode::Disabled)?, &ledger)?;
		expect_eq!(outcome.report().status(), TerminalStatus::WorkLimit);
		expect_eq!(outcome.program().ssa().snapshot(), snapshot);
		expect_eq!(ledger.usage().work, work);
	}
	Ok(())
}

#[gtest]
fn structured_pipeline_releases_scratch_before_terminal_comparison() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "pipeline.qasm")?.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::new(10_000_000, 1024 * 1024)?);
	let outcome =
		program.optimize_structured(&options(1, ApproximationMode::Disabled)?, &ledger)?;
	expect_eq!(outcome.report().status(), TerminalStatus::Complete);
	expect_true!(outcome.report().exact_report().is_some());
	expect_lt!(ledger.usage().retained_bytes, 1024 * 1024);
	Ok(())
}

#[gtest]
fn structured_pipeline_compares_branch_blocks_without_frequency_assumptions() -> Result<()> {
	let program = Program::<Constructed>::parse(
		"input bool flag; qubit q; if (flag) { h q; h q; } else { x q; }",
		"branches.qasm",
	)?
	.verify()?;
	let outcome = program.optimize_structured(
		&options(1, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_true!(outcome.report().exact_report().is_some());
	expect_true!(
		outcome
			.program()
			.ssa()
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
	outcome.into_program().lower()?.plan()?;
	Ok(())
}

#[gtest]
fn structured_pipeline_declines_unknown_mpi_communication() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "mpi.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let options = OptimizationOptions::new(
		OptimizationTarget::once(
			DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, true, false, 0, 2, 1)?,
			CostProfile::NativeV2(quest_compile::NativeWeights::default()),
		)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let outcome =
		program.optimize_structured(&options, &BudgetLedger::new(OptimizationLimits::default()))?;
	expect_true!(
		outcome
			.report()
			.skipped_stages()
			.contains(&StructuredSkippedStage::UnknownCommunication)
	);
	expect_eq!(outcome.program().ssa().snapshot(), snapshot);
	Ok(())
}

#[gtest]
fn structured_pipeline_rejects_wrong_deployment_before_resource_fallback() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; h q;", "width.qasm")?.verify()?;
	let result = program.optimize_structured(
		&options(2, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	);
	expect_true!(matches!(
		result,
		Err(StructuredTerminalError::Circuit(Error::Budget(
			"terminal target width"
		)))
	));
	Ok(())
}

fn options(
	width: usize,
	approximation: ApproximationMode,
) -> quest_compile::Result<OptimizationOptions> {
	OptimizationOptions::new(
		OptimizationTarget::once(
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
			CostProfile::NativeV2(quest_compile::NativeWeights::default()),
		)?,
		OptimizationLimits::default(),
		approximation,
	)
}

#[gtest]
fn structured_terminal_publishes_ssa_and_oracles_together() -> Result<()> {
	let source = "qubit q; h q; x q;";
	let program = Program::<Constructed>::parse(source, "terminal.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&ledger,
	)?;
	expect_eq!(outcome.report().fused_windows(), 1);
	expect_eq!(
		outcome.report().claim().kind(),
		PassClaim::NumericalRounding
	);
	expect_ne!(outcome.program().ssa().snapshot(), snapshot);
	let plan = outcome.into_program().lower()?.plan()?;
	expect_eq!(plan.oracle_captures().len(), 1);
	expect_eq!(
		plan.syntax(),
		&Program::<Constructed>::parse(source, "terminal.qasm")?
			.verify()?
			.lower()?
			.plan()?
			.syntax()
			.clone()
	);
	Ok(())
}

#[gtest]
fn user_gate_bodies_stay_symbolic_for_inverse_and_negative_power() -> Result<()> {
	let program = Program::<Constructed>::parse(
		"gate pair q { h q; x q; } qubit q; inv @ pair q; pow(-2) @ pair q;",
		"gate.qasm",
	)?
	.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&ledger,
	)?;
	expect_eq!(outcome.report().fused_windows(), 0);
	expect_true!(
		outcome
			.into_program()
			.lower()?
			.plan()?
			.oracle_captures()
			.is_empty()
	);
	Ok(())
}

#[gtest]
fn global_approximation_skips_uncertified_fusion_and_zero_wire_windows() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "global.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let mode = ApproximationMode::global(RBig::from_parts_signed(1.into(), 100.into()))?;
	let outcome = program.fuse_terminal(TerminalOptions::default(), &options(1, mode)?, &ledger)?;
	expect_eq!(outcome.program().ssa().snapshot(), snapshot);
	expect_eq!(outcome.report().fused_windows(), 0);
	let program =
		Program::<Constructed>::parse("qubit q; gphase(0.25); gphase(0.5);", "scalar.qasm")?
			.verify()?;
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&ledger,
	)?;
	expect_eq!(outcome.report().fused_windows(), 0);
	Ok(())
}

#[gtest]
fn mixed_parameter_bodies_fuse_and_dynamic_or_trapping_windows_stay_separate() -> Result<()> {
	let program = Program::<Constructed>::parse(
		"def pair(qubit a) { h a; x a; } qubit q; pair(q);",
		"mixed.qasm",
	)?
	.verify()?;
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(outcome.report().fused_windows(), 1);
	expect_eq!(
		outcome
			.report()
			.rewrites()
			.first()
			.ok_or(Error::InvalidId)?
			.inputs
			.len(),
		2
	);
	outcome.into_program().lower()?.plan()?;
	let program =
		Program::<Constructed>::parse("qubit[2] q; input int i; h q[i]; x q[i];", "dynamic.qasm")?
			.verify()?;
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(2, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(outcome.report().fused_windows(), 0);
	Ok(())
}

#[gtest]
fn exhausted_structured_transaction_keeps_original_snapshot_and_bank() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "budget.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let admitted = quest_compile::Optimizer::from_verified_structured(
		program.clone(),
		options(1, ApproximationMode::Disabled)?,
	)?
	.ledger()
	.usage()
	.work;
	let ledger = BudgetLedger::new(OptimizationLimits::new(admitted, 256 * 1024 * 1024)?);
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&ledger,
	)?;
	expect_eq!(outcome.report().status(), TerminalStatus::WorkLimit);
	expect_eq!(outcome.program().ssa().snapshot(), snapshot);
	expect_eq!(outcome.report().fused_windows(), 0);
	expect_true!(
		outcome
			.into_program()
			.lower()?
			.plan()?
			.oracle_captures()
			.is_empty()
	);
	Ok(())
}

#[cfg(feature = "macros")]
#[gtest]
fn synthetic_capture_is_fresh_beside_existing_oracle_and_scalar_captures() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let fragment =
		OracleFragment::from_program(builder.finish()?.bind(&[])?, 0.0, MatrixPolicy::default())?;
	let program = circuit! { oracle existing[1] = ${fragment}; qubit q; existing q; rx(${0.3_f64}) q; h q; x q; }?.verify()?;
	let old = program.clone().lower()?.plan()?;
	let old_capture = *old
		.oracle_captures()
		.keys()
		.next()
		.ok_or(Error::InvalidId)?;
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(outcome.report().fused_windows(), 1);
	let capture = outcome
		.report()
		.rewrites()
		.first()
		.ok_or(Error::InvalidId)?
		.capture;
	expect_ne!(capture, old_capture);
	expect_ge!(capture, old.captures().len());
	expect_eq!(
		outcome
			.into_program()
			.lower()?
			.plan()?
			.oracle_captures()
			.len(),
		2
	);
	Ok(())
}

#[gtest]
fn semantic_storage_exhaustion_keeps_the_original_publication() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "storage.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let default = options(1, ApproximationMode::Disabled)?;
	let small = OptimizationOptions::new(
		default.target().clone(),
		OptimizationLimits::new(10_000_000, 1)?,
		ApproximationMode::Disabled,
	)?;
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&small,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(outcome.report().status(), TerminalStatus::StorageLimit);
	expect_eq!(outcome.program().ssa().snapshot(), snapshot);
	expect_eq!(outcome.report().fused_windows(), 0);
	Ok(())
}

#[gtest]
fn published_oracle_releases_terminal_scratch_and_then_its_own_storage() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "lease.qasm")?.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let outcome = program.fuse_terminal(
		TerminalOptions::default(),
		&options(1, ApproximationMode::Disabled)?,
		&ledger,
	)?;
	expect_eq!(outcome.report().fused_windows(), 1);
	let retained = u64::try_from(outcome.program().retained_bytes()?)?;
	let usage = ledger.usage();
	// One two-gate rewrite, a single interface and one matrix allocation key.
	expect_gt!(usage.retained_bytes, retained);
	expect_lt!(usage.retained_bytes, retained.saturating_add(4096));
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	expect_eq!(ledger.usage().work, usage.work);
	Ok(())
}

#[cfg(feature = "macros")]
#[gtest]
fn nested_oracle_matrix_is_charged_until_the_last_publication_drops() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "nested.qasm")?.verify()?;
	let plan = program
		.fuse_terminal(
			TerminalOptions::default(),
			&options(1, ApproximationMode::Disabled)?,
			&BudgetLedger::new(OptimizationLimits::default()),
		)?
		.into_program()
		.lower()?
		.plan()?;
	let fragment = plan
		.oracle_captures()
		.values()
		.next()
		.ok_or(Error::InvalidId)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.oracle(fragment, &[builder.qubit(0)?], &[])?;
	let outer =
		OracleFragment::from_program(builder.finish()?.bind(&[])?, 1e-10, MatrixPolicy::default())?;
	let nested = circuit! { oracle pair[1] = ${outer}; qubit q; pair q; }?.verify()?;
	let mode = ApproximationMode::global(RBig::from_parts_signed(1.into(), 100.into()))?;
	let options = options(1, mode)?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let first = nested
		.clone()
		.fuse_terminal(TerminalOptions::default(), &options, &ledger)?;
	let one = ledger.usage();
	let second = nested
		.clone()
		.fuse_terminal(TerminalOptions::default(), &options, &ledger)?;
	let both = ledger.usage();
	expect_gt!(both.retained_bytes, one.retained_bytes);
	expect_le!(
		both.retained_bytes.saturating_add(128),
		one.retained_bytes.saturating_mul(2)
	);
	drop(first);
	expect_eq!(ledger.usage().retained_bytes, one.retained_bytes);
	drop(second);
	expect_eq!(ledger.usage().retained_bytes, 0);
	let tiny = BudgetLedger::new(OptimizationLimits::new(1, 1024 * 1024)?);
	let result = nested.fuse_terminal(TerminalOptions::default(), &options, &tiny);
	expect_true!(matches!(
		result,
		Err(StructuredTerminalError::Circuit(Error::WorkLimit))
	));
	expect_eq!(tiny.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn structured_oracle_rechecks_a_four_wire_product_before_publication() -> Result<()> {
	let options = OptimizationOptions::new(
		OptimizationTarget::once(
			DeploymentSnapshot::new(
				DeploymentKind::StateVector,
				4,
				false,
				false,
				false,
				0,
				1,
				16,
			)?,
			CostProfile::NativeV2(quest_compile::NativeWeights {
				dispatch: std::num::NonZeroU32::MAX,
				..quest_compile::NativeWeights::default()
			}),
		)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let mut builder = QuantumRegionBuilder::new(4, 0)?;
	builder.gate(Gate::Swap, &[builder.qubit(0)?, builder.qubit(1)?], &[])?;
	builder.gate(Gate::Swap, &[builder.qubit(2)?, builder.qubit(3)?], &[])?;
	let reference = BudgetLedger::new(OptimizationLimits::default());
	let finite = builder.finish()?.bind(&[])?.schedule_and_fuse(
		TerminalOptions::default(),
		options.target(),
		&reference,
	)?;
	verify_eq!(finite.report().fusions(), 1)?;
	let program = Program::<Constructed>::parse(
		"qubit a; qubit b; qubit c; qubit d; swap a,b; swap c,d;",
		"validation.qasm",
	)?
	.verify()?;
	let snapshot = program.ssa().snapshot();
	// Even after admitting the finite product, a 16-by-16 Gram check costs 65,536 units.
	let work = reference.usage().work.saturating_add(65_535);
	let ledger = BudgetLedger::new(OptimizationLimits::new(work, 256 * 1024 * 1024)?);
	let outcome = program
		.clone()
		.fuse_terminal(TerminalOptions::default(), &options, &ledger)?;
	expect_eq!(outcome.report().status(), TerminalStatus::WorkLimit);
	expect_eq!(outcome.report().claim().kind(), PassClaim::Unchanged);
	expect_eq!(outcome.program().ssa().snapshot(), snapshot);
	expect_ge!(ledger.usage().work, reference.usage().work);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	let full = BudgetLedger::new(OptimizationLimits::default());
	let outcome = program.fuse_terminal(TerminalOptions::default(), &options, &full)?;
	expect_eq!(outcome.report().fused_windows(), 1);
	expect_gt!(full.usage().work, work);
	Ok(())
}

#[gtest]
fn structured_comparison_exhaustion_preserves_the_admitted_rounded_baseline() -> Result<()> {
	let source = "qubit q; h q; h q; barrier q; h q; x q;";
	let program = Program::<Constructed>::parse(source, "comparison.qasm")?.verify()?;
	let snapshot = program.ssa().snapshot();
	let options = options(1, ApproximationMode::Disabled)?;
	let full = BudgetLedger::new(OptimizationLimits::default());
	let winner = program.clone().optimize_structured(&options, &full)?;
	expect_true!(winner.report().exact_report().is_some());
	let retained = u64::try_from(winner.program().retained_bytes()?)?;
	expect_gt!(full.usage().retained_bytes, retained);
	expect_lt!(full.usage().retained_bytes, retained.saturating_add(4096));
	drop(winner);
	expect_eq!(full.usage().retained_bytes, 0);
	let ledger = BudgetLedger::new(OptimizationLimits::new(
		full.usage().work.saturating_sub(1),
		256 * 1024 * 1024,
	)?);
	let outcome = program.optimize_structured(&options, &ledger)?;
	expect_eq!(outcome.report().status(), TerminalStatus::WorkLimit);
	expect_eq!(
		outcome.report().claim().kind(),
		PassClaim::NumericalRounding
	);
	expect_eq!(
		outcome.report().claim().input(),
		OptimizerSnapshot::Structured(snapshot)
	);
	expect_eq!(
		outcome.report().claim().output(),
		OptimizerSnapshot::Structured(outcome.program().ssa().snapshot())
	);
	expect_true!(outcome.report().exact_report().is_none());
	let plan = outcome.into_program().lower()?.plan()?;
	expect_eq!(plan.oracle_captures().len(), 2);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn structured_terminal_replays_the_peak_and_falls_back_one_byte_short() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "peak.qasm")?.verify()?;
	let options = options(1, ApproximationMode::Disabled)?;
	let run = |ledger: &BudgetLedger| {
		program
			.clone()
			.fuse_terminal(TerminalOptions::default(), &options, ledger)
	};
	let full = BudgetLedger::new(OptimizationLimits::default());
	let winner = run(&full)?;
	let usage = full.usage();
	expect_gt!(usage.peak_bytes, usage.retained_bytes);
	expect_eq!(winner.report().status(), TerminalStatus::Complete);
	let exact = BudgetLedger::new(OptimizationLimits::new(usage.work, usage.peak_bytes)?);
	let replay = run(&exact)?;
	expect_eq!(replay.report().claim().kind(), PassClaim::NumericalRounding);
	expect_eq!(replay.report().status(), TerminalStatus::Complete);
	expect_eq!(exact.usage(), usage);
	let short = BudgetLedger::new(OptimizationLimits::new(
		usage.work,
		usage.peak_bytes.saturating_sub(1),
	)?);
	let fallback = run(&short)?;
	expect_eq!(fallback.report().status(), TerminalStatus::StorageLimit);
	expect_eq!(fallback.report().claim().kind(), PassClaim::Unchanged);
	expect_eq!(
		fallback.program().ssa().snapshot(),
		program.ssa().snapshot()
	);
	expect_lt!(short.usage().peak_bytes, usage.peak_bytes);
	drop(fallback);
	expect_eq!(short.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn structured_terminal_reports_a_configured_skip_even_after_a_complete_search() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "limit.qasm")?.verify()?;
	let outcome = program.fuse_terminal(
		TerminalOptions::new(64, 1, 32, 383, 64 * 1024 * 1024)?,
		&options(1, ApproximationMode::Disabled)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(outcome.report().status(), TerminalStatus::Complete);
	expect_eq!(outcome.report().fused_windows(), 0);
	expect_eq!(
		outcome.report().fusion_status(),
		Some(FusionStatus::MatrixBytes)
	);
	Ok(())
}
