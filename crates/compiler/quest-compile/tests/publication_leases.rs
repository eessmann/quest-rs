//! Request-wide admission through consuming optimizer publications.
use googletest::{Result, prelude::*};
use quest_compile::*;

fn target(profile: CostProfile, width: usize) -> quest_compile::Result<OptimizationTarget> {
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
		profile,
	)
}

fn one_matrix() -> quest_compile::Result<BoundRegion> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.numerical(
		BoundGate::H.matrix(MatrixPolicy::default())?,
		&[b.qubit(0)?],
		&[],
	)?;
	b.finish()?.bind(&[])
}

#[gtest]
fn overlapping_publications_hold_one_matrix_until_its_last_owner_drops() -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let target = target(CostProfile::CliffordTV2, 1)?;
	let admit = |input: &BoundRegion| {
		input
			.clone()
			.optimize_for(&target)
			.map_err(|_| Error::InvalidId)
	};
	let source = one_matrix()?;
	let first = admit(&source)?;
	let one = first.ledger().usage().retained_bytes;
	drop(first);
	// Clone matches `admit`'s `Vec::clone` capacity shrinking so both leases measure the same allocation.
	#[allow(clippy::redundant_clone)]
	let second =
		TargetOptimizer::from_bound(source.clone(), TargetOptions::default_for(target.clone()))?
			.optimize()?;
	let second_ledger = second.ledger().clone();
	expect_eq!(second_ledger.usage().retained_bytes, one);
	drop(second);
	expect_eq!(second_ledger.usage().retained_bytes, 0);
	let _ = admit(&one_matrix()?)?;
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

fn competing() -> quest_compile::Result<BoundRegion> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	for (wire, gate) in [
		(0, Gate::H),
		(0, Gate::X),
		(1, Gate::H),
		(0, Gate::Z),
		(1, Gate::X),
	] {
		b.gate(gate, &[b.qubit(wire)?], &[])?;
	}
	b.finish()?.bind(&[])
}

#[gtest]
fn a_winning_baseline_survives_exhaustion_on_the_reordered_challenger() -> Result<()> {
	let target = target(CostProfile::default(), 2)?;
	let options = TerminalOptions::new(64, 1, 32, 1024 * 1024, 64 * 1024 * 1024)?;
	let run = |limits| -> quest_compile::Result<_> {
		let input = competing()?;
		let snapshot = input.snapshot_id();
		let opts = TargetOptions::default_for(target.clone())
			.with_limits(limits)
			.with_terminal(options);
		let outcome = TargetOptimizer::from_bound(input, opts)?
			.optimize()
			.map_err(|_| Error::InvalidId)?;
		expect_eq!(
			outcome.source_snapshot_id(),
			OptimizerSnapshot::Bound(snapshot)
		);
		expect_eq!(
			outcome.claim().output(),
			OptimizerSnapshot::Target(outcome.snapshot_id())
		);
		expect_eq!(outcome.claim().kind(), PassClaim::NumericalRounding);
		let ledger = outcome.ledger().clone();
		let usage = ledger.usage();
		let result = (
			outcome.report().status(),
			outcome.report().reordered(),
			outcome.report().fused_windows(),
		);
		drop(outcome);
		expect_eq!(ledger.usage().retained_bytes, 0);
		Ok((result, usage))
	};
	let (complete, usage) = run(OptimizationLimits::default())?;
	expect_eq!(complete, (TerminalStatus::Complete, true, 1));
	expect_lt!(usage.peak_bytes, 256 * 1024);
	expect_lt!(usage.retained_bytes, usage.peak_bytes);
	let exact = OptimizationLimits::new(usage.work, usage.peak_bytes)?;
	expect_eq!(run(exact)?, (complete, usage));
	let work = OptimizationLimits::new(usage.work.saturating_sub(1), usage.peak_bytes)?;
	expect_eq!(run(work)?.0, (TerminalStatus::WorkLimit, false, 1));
	let bytes = OptimizationLimits::new(usage.work, usage.peak_bytes.saturating_sub(1))?;
	expect_eq!(run(bytes)?.0, (TerminalStatus::StorageLimit, false, 1));
	Ok(())
}

#[gtest]
fn bound_search_transfers_the_last_admitted_order_and_its_guarantee() -> Result<()> {
	let target = target(CostProfile::default(), 2)?;
	let complete = competing()?.optimize_for(&target)?;
	expect_eq!(complete.report().status(), TerminalStatus::Complete);
	let full_work = complete.ledger().usage().work;
	let opts = TargetOptions::default_for(target).with_limits(OptimizationLimits::new(
		full_work.saturating_sub(1),
		256 * 1024 * 1024,
	)?);
	let optimizer = TargetOptimizer::from_bound(competing()?, opts)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search(BeamOptions::default())?;
	expect_eq!(outcome.stop_reason(), StopReason::WorkLimit);
	expect_eq!(outcome.budget(), ledger.usage());
	expect_lt!(outcome.budget().retained_bytes, 64 * 1024);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn beam_releases_generator_scratch_losers_and_replaced_input() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let bound = builder.finish()?.bind(&[])?;
	let options = TargetOptions::default_for(target(CostProfile::default(), 1)?);
	let optimizer = TargetOptimizer::from_bound(bound, options)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search(BeamOptions::default())?;
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	expect_eq!(ledger.usage(), outcome.budget());
	expect_lt!(outcome.budget().retained_bytes, 64 * 1024);
	expect_lt!(outcome.budget().retained_bytes, outcome.budget().peak_bytes);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn input_admission_rejects_one_byte_short_and_releases_on_drop() -> Result<()> {
	let options = |limits| -> quest_compile::Result<TargetOptions> {
		Ok(TargetOptions::default_for(target(CostProfile::CliffordTV2, 1)?).with_limits(limits))
	};
	let source = one_matrix()?;
	let optimizer =
		TargetOptimizer::from_bound(source.clone(), options(OptimizationLimits::default())?)?;
	let ledger = optimizer.ledger().clone();
	let usage = ledger.usage();
	let short = OptimizationLimits::new(usage.work, usage.peak_bytes.saturating_sub(1))?;
	expect_true!(matches!(
		TargetOptimizer::from_bound(source.clone(), options(short)?),
		Err(Error::StorageLimit)
	));
	let exact = OptimizationLimits::new(usage.work, usage.peak_bytes)?;
	// Clone matches `optimizer`'s `Vec::clone` capacity shrinking so `exact` equals `usage.peak_bytes`.
	#[allow(clippy::redundant_clone)]
	let admitted = TargetOptimizer::from_bound(source.clone(), options(exact)?)?;
	expect_eq!(admitted.ledger().usage(), usage);
	drop(admitted);
	drop(optimizer);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn an_admitted_structured_input_survives_search_report_exhaustion() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "search.qasm")?.compile()?;
	let options = TargetOptions::default_for(target(CostProfile::default(), 1)?);
	let optimizer = TargetOptimizer::from_executable(program, options)?;
	let ledger = optimizer.ledger().clone();
	let remaining = OptimizationLimits::default()
		.max_bytes()
		.saturating_sub(ledger.usage().retained_bytes);
	let held = ledger.reserve(BudgetCategory::Frontier, 0, remaining)?;
	let outcome = optimizer.optimize()?;
	expect_eq!(outcome.stop_reason(), StopReason::StorageLimit);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, held.bytes());
	drop(held);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn structured_admission_reserves_work_for_matrix_free_specialization_history() -> Result<()> {
	use quest_compile::language::vm::RunInputs;
	let original = Program::<Constructed>::parse("qubit q; h q;", "history.qasm")?.verify()?;
	let mut program = original.clone();
	for _ in 0..32 {
		program = program.specialize_partial(&RunInputs::default())?;
	}
	#[allow(clippy::result_large_err)]
	let admit = |source: Program<Verified>, limits| -> std::result::Result<_, CompilerError> {
		let options =
			TargetOptions::default_for(target(CostProfile::CliffordTV2, 1)?).with_limits(limits);
		let exec = source
			.compile()
			.map_err(quest_compile::StructuredTerminalError::Language)?;
		Ok(TargetOptimizer::from_executable(exec, options)?)
	};
	let baseline = admit(original, OptimizationLimits::default())?
		.ledger()
		.usage();
	let measured = admit(program.clone(), OptimizationLimits::default())?
		.ledger()
		.usage();
	expect_ge!(measured.work, baseline.work.saturating_add(32));
	let exact = OptimizationLimits::new(measured.work, measured.peak_bytes)?;
	expect_eq!(admit(program.clone(), exact)?.ledger().usage(), measured);
	let short = OptimizationLimits::new(measured.work.saturating_sub(1), measured.peak_bytes)?;
	expect_true!(matches!(
		admit(program, short),
		Err(CompilerError::Semantic(Error::WorkLimit))
	));
	Ok(())
}

#[gtest]
fn the_last_generator_preserves_request_work_exhaustion() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	let source = builder.finish()?;
	let (_, pass) = source.clone().optimize_exact()?;
	let run = |limits| -> Result<_> {
		let options =
			TargetOptions::default_for(target(CostProfile::CliffordTV2, 1)?).with_limits(limits);
		Ok(
			TargetOptimizer::from_bound(source.clone().bind(&[])?, options)?
				.search(BeamOptions::new(1, 1, 1, 1)?)?,
		)
	};
	let full = run(OptimizationLimits::default())?;
	let limit = full
		.budget()
		.work
		.checked_sub(u64::try_from(pass.work)?)
		.and_then(|work| work.checked_add(1))
		.ok_or(Error::InvalidId)?;
	let outcome = run(OptimizationLimits::new(limit, 256 * 1024 * 1024)?)?;
	expect_eq!(outcome.budget().work, limit);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	expect_eq!(outcome.stop_reason(), StopReason::WorkLimit);
	Ok(())
}
