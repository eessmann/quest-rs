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
			.schedule_and_fuse(TerminalOptions::default(), &target, &ledger)
	};
	let source = one_matrix()?;
	let first = admit(&source)?;
	let one = ledger.usage().retained_bytes;
	let alias = admit(&source)?;
	let both = ledger.usage().retained_bytes;
	expect_lt!(both.saturating_sub(one), one);
	drop(first);
	expect_eq!(ledger.usage().retained_bytes, one);
	let independent = admit(&one_matrix()?)?;
	expect_eq!(ledger.usage().retained_bytes, one.saturating_mul(2));
	drop(alias);
	expect_eq!(ledger.usage().retained_bytes, one);
	drop(independent);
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
		let ledger = BudgetLedger::new(limits);
		let input = competing()?;
		let snapshot = input.snapshot_id();
		let outcome = input.schedule_and_fuse(options, &target, &ledger)?;
		expect_eq!(
			outcome.report().claim().input(),
			OptimizerSnapshot::Bound(snapshot)
		);
		expect_eq!(
			outcome.report().claim().output(),
			OptimizerSnapshot::Bound(outcome.program().snapshot_id())
		);
		expect_eq!(
			outcome.report().claim().kind(),
			PassClaim::NumericalRounding
		);
		let usage = ledger.usage();
		let result = (
			outcome.report().status(),
			outcome.report().reordered(),
			outcome.report().fusions(),
		);
		outcome.into_program().plan()?;
		expect_eq!(ledger.usage().retained_bytes, 0);
		Ok((result, usage))
	};
	let (complete, usage) = run(OptimizationLimits::default())?;
	expect_eq!(complete, (TerminalStatus::Complete, true, 3));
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
	let full = BudgetLedger::new(OptimizationLimits::default());
	let complete = competing()?.schedule_and_fuse(TerminalOptions::default(), &target, &full)?;
	expect_eq!(complete.report().status(), TerminalStatus::Complete);
	let configured =
		|limits| OptimizationOptions::new(target.clone(), limits, ApproximationMode::Disabled);
	let admission =
		Optimizer::from_bound(competing()?, configured(OptimizationLimits::default())?)?
			.finish_without_search()
			.budget();
	let limit = admission
		.work
		.saturating_add(5 * 8192)
		.saturating_add(full.usage().work)
		.saturating_sub(1);
	let optimizer = Optimizer::from_bound(
		competing()?,
		configured(OptimizationLimits::new(limit, 256 * 1024 * 1024)?)?,
	)?;
	let ledger = optimizer.ledger().clone();
	let snapshot = optimizer.snapshot_id();
	let outcome = optimizer.search(BeamOptions::default())?;
	expect_eq!(outcome.stop_reason(), StopReason::WorkLimit);
	expect_eq!(outcome.claim().input(), snapshot);
	expect_eq!(outcome.claim().output(), outcome.snapshot_id());
	expect_eq!(outcome.claim().kind(), PassClaim::NumericalRounding);
	expect_eq!(outcome.budget(), ledger.usage());
	expect_lt!(outcome.budget().retained_bytes, 64 * 1024);
	let OptimizerInput::Bound(published) = outcome.into_input() else {
		return fail!("expected bound publication");
	};
	expect_lt!(published.instructions().len(), 5);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn beam_releases_generator_scratch_losers_and_replaced_input() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let options = OptimizationOptions::new(
		target(CostProfile::default(), 1)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], options)?;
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
fn input_admission_rejects_one_byte_short_and_shares_payload_across_bound_callers() -> Result<()> {
	let options = |limits| {
		OptimizationOptions::new(
			target(CostProfile::CliffordTV2, 1)?,
			limits,
			ApproximationMode::Disabled,
		)
	};
	let source = one_matrix()?;
	let optimizer = Optimizer::from_bound(source.clone(), options(OptimizationLimits::default())?)?;
	let ledger = optimizer.ledger().clone();
	let usage = ledger.usage();
	let short = OptimizationLimits::new(usage.work, usage.peak_bytes.saturating_sub(1))?;
	expect_true!(matches!(
		Optimizer::from_bound(source.clone(), options(short)?),
		Err(Error::StorageLimit)
	));
	let exact = OptimizationLimits::new(usage.work, usage.peak_bytes)?;
	let admitted = Optimizer::from_bound(source.clone(), options(exact)?)?;
	expect_eq!(admitted.ledger().usage(), usage);
	let outcome = optimizer.finish_without_search();
	let first = ledger.usage().retained_bytes;
	let alias = source.schedule_and_fuse(
		TerminalOptions::default(),
		options(OptimizationLimits::default())?.target(),
		&ledger,
	)?;
	let shared = ledger.usage().retained_bytes.saturating_sub(first);
	drop(outcome);
	expect_gt!(ledger.usage().retained_bytes, shared);
	drop(alias);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn an_admitted_structured_input_survives_search_report_exhaustion() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q; x q;", "search.qasm")?.verify()?;
	let options = OptimizationOptions::new(
		target(CostProfile::default(), 1)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let optimizer = Optimizer::from_verified_structured(program, options)?;
	let snapshot = optimizer.snapshot_id();
	let ledger = optimizer.ledger().clone();
	let remaining = OptimizationLimits::default()
		.max_bytes()
		.saturating_sub(ledger.usage().retained_bytes);
	let held = ledger.reserve(BudgetCategory::Frontier, 0, remaining)?;
	let outcome = optimizer.search(BeamOptions::default())?;
	expect_eq!(outcome.stop_reason(), StopReason::StorageLimit);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	expect_eq!(outcome.snapshot_id(), snapshot);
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
	let admit = |source, limits| {
		let options = OptimizationOptions::new(
			target(CostProfile::CliffordTV2, 1)?,
			limits,
			ApproximationMode::Disabled,
		)?;
		Optimizer::from_verified_structured(source, options)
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
	expect_true!(matches!(admit(program, short), Err(Error::WorkLimit)));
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
		let options = OptimizationOptions::new(
			target(CostProfile::CliffordTV2, 1)?,
			limits,
			ApproximationMode::Disabled,
		)?;
		Ok(Optimizer::from_region(source.clone(), &[], options)?
			.search(BeamOptions::new(1, 1, 1, 1)?)?)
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
