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
