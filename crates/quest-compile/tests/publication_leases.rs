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
	let admit =
		|input: BoundRegion| input.schedule_and_fuse(TerminalOptions::default(), &target, &ledger);
	let source = one_matrix()?;
	let first = admit(source.clone())?;
	let one = ledger.usage().retained_bytes;
	let alias = admit(source.clone())?;
	let both = ledger.usage().retained_bytes;
	expect_lt!(both.saturating_sub(one), one);
	drop(first);
	expect_eq!(ledger.usage().retained_bytes, one);
	let independent = admit(one_matrix()?.clone())?;
	expect_eq!(ledger.usage().retained_bytes, one.saturating_mul(2));
	drop(alias);
	expect_eq!(ledger.usage().retained_bytes, one);
	drop(independent);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

fn competing() -> quest_compile::Result<BoundRegion> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	for (wire, gate) in [(0,Gate::H),(0,Gate::X),(1,Gate::H),(0,Gate::Z),(1,Gate::X)] {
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
		expect_eq!(outcome.report().claim().input(), OptimizerSnapshot::Bound(snapshot));
		expect_eq!(outcome.report().claim().output(), OptimizerSnapshot::Bound(outcome.program().snapshot_id()));
		expect_eq!(outcome.report().claim().kind(), PassClaim::NumericalRounding);
		let usage = ledger.usage();
		let result = (outcome.report().status(), outcome.report().reordered(), outcome.report().fusions());
		outcome.into_program().plan()?;
		expect_eq!(ledger.usage().retained_bytes, 0);
		Ok((result,usage))
	};
	let (complete, usage) = run(OptimizationLimits::default())?;
	expect_eq!(complete, (TerminalStatus::Complete,true,3));
	expect_lt!(usage.peak_bytes, 256 * 1024);
	expect_lt!(usage.retained_bytes, usage.peak_bytes);
	let exact = OptimizationLimits::new(usage.work, usage.peak_bytes)?;
	expect_eq!(run(exact)?, (complete, usage));
	let work = OptimizationLimits::new(usage.work.saturating_sub(1), usage.peak_bytes)?;
	expect_eq!(run(work)?.0, (TerminalStatus::WorkLimit,false,1));
	let bytes = OptimizationLimits::new(usage.work, usage.peak_bytes.saturating_sub(1))?;
	expect_eq!(run(bytes)?.0, (TerminalStatus::StorageLimit,false,1));
	Ok(())
}
