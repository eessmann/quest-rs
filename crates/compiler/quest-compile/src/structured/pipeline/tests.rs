use super::{BlockCompare, compare};
use crate::{
	BudgetLedger, Constructed, CostComparison, CostProfile, DeploymentKind, DeploymentSnapshot,
	OptimizationTarget, Program, StructuredTerminalOutcome, TargetOptions, Verified,
};
use googletest::prelude::*;
use quest_language::{semantic::CompileLimits, ssa::InstructionKind as K};

fn compile(text: &str, ledger: &BudgetLedger) -> Result<StructuredTerminalOutcome> {
	let program = Program::<Constructed>::parse(text, "forecast.qasm")?.verify()?;
	baseline(program, ledger)
}
fn baseline(
	program: Program<Verified>,
	ledger: &BudgetLedger,
) -> Result<StructuredTerminalOutcome> {
	let lease = ledger.admit_structured(&program, 0)?;
	// Structural scoring never fuses, so this leaves the snapshot intact.
	Ok(program.fuse_terminal_admitted(&options(CostProfile::CliffordTV2)?, ledger, lease, 0)?)
}
fn options(profile: CostProfile) -> Result<TargetOptions> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, false, false, 0, 1, 4)?;
	Ok(TargetOptions::default_for(OptimizationTarget::once(
		deployment, profile,
	)?))
}

#[gtest]
fn native_comparison_tracks_actual_measured_wires_across_snapshots() -> Result<()> {
	let opts = options(CostProfile::default())?;
	let ledger = BudgetLedger::new(opts.limits());
	let baseline = compile(
		"qubit[2] q; h q[1]; x q[1]; bit b = measure q[1]; reset q;",
		&ledger,
	)?;
	let blocks = baseline.program().ssa().blocks().len();
	let source = baseline.program().clone();
	let lease = ledger.admit_structured(&source, 0)?;
	let candidate = source.fuse_terminal_admitted(&opts, &ledger, lease, 0)?;
	let report = candidate.report();
	verify_eq!(report.rewrites().len(), 1)?;
	verify_eq!(
		compare(&candidate, &baseline, blocks, &opts, &ledger)?,
		BlockCompare::Cost(CostComparison::Better)
	)?;
	let mut changed = candidate.program().ssa().clone().into_unverified();
	let last = changed
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.iter_mut()
		.rev()
		.find(|op| matches!(op.kind, K::Take { .. }))
		.or_fail()?;
	let K::Take { indices } = &mut last.kind else {
		return fail!("missing take");
	};
	let quest_language::ssa::LinearType::Register { out, .. } =
		&mut last.linear_results.first_mut().or_fail()?.ty
	else {
		return fail!("missing remainder");
	};
	*indices.first_mut().or_fail()? = 0;
	*out.first_mut().or_fail()? = 0;
	let bank = candidate.program().oracle_bank().clone();
	let program = candidate
		.into_program()
		.publish_oracles(changed.verify_target(CompileLimits::default())?, bank)?;
	let different = self::baseline(program, &ledger)?;
	verify_eq!(
		compare(&different, &baseline, blocks, &opts, &ledger)?,
		BlockCompare::EffectSequenceChanged
	)
}

#[gtest]
fn structural_comparison_keeps_barrier_paths_and_declines_unmodeled_effects() -> Result<()> {
	let opts = options(CostProfile::CliffordTV2)?;
	let ledger = BudgetLedger::new(opts.limits());
	let candidate = compile("qubit[2] q; t q[0]; t q[1];", &ledger)?;
	for (source, expected) in [
		(
			"qubit[2] q; t q[0]; barrier q[0],q[1]; t q[1];",
			CostComparison::Better,
		),
		(
			"qubit[2] q; t q[0]; barrier; t q[1];",
			CostComparison::Better,
		),
		(
			"qubit[2] q; t q[0]; reset q; t q[1];",
			CostComparison::Unscorable,
		),
	] {
		let baseline = compile(source, &ledger)?;
		verify_eq!(
			compare(
				&candidate,
				&baseline,
				baseline.program().ssa().blocks().len(),
				&opts,
				&ledger
			)?,
			BlockCompare::Cost(expected)
		)?;
	}
	Ok(())
}

const MIXED: &str = "qubit[2] q; h q[1]; h q[1]; barrier q; x q[0]; z q[0]; reset q[1];";
const DYNAMIC: &str = "qubit[2] q; input int i; h q[0]; h q[0]; x q[i];";

#[gtest]
fn only_a_strict_improvement_composes_exact_cleanup_and_fusion_claims() -> Result<()> {
	use crate::{OptimizerSnapshot, PassClaim, TerminalStatus};
	let opts = options(CostProfile::default())?;
	let ledger = BudgetLedger::new(opts.limits());
	let source = compile(MIXED, &ledger)?;
	let initial = OptimizerSnapshot::Structured(source.program().ssa().snapshot());
	let (source, _, input) = source.into_parts();
	let storage = ledger.reserve(crate::BudgetCategory::Provenance, 0, 0)?;
	let graph = source.optimize_structured_admitted(&opts, &ledger, input, storage)?;
	let report = graph.report();
	verify_eq!(report.status, TerminalStatus::Complete)?;
	let exact = report.exact.as_ref().or_fail()?;
	let terminal = report.terminal.as_ref().or_fail()?;
	verify_eq!(exact.inverse_pairs, 1)?;
	verify_eq!(terminal.rewrites().len(), 1)?;
	verify_eq!(exact.claim().output(), terminal.claim().input())?;
	verify_eq!(report.claim.input(), initial)?;
	verify_eq!(
		report.claim.output(),
		OptimizerSnapshot::Structured(graph.program().ssa().snapshot())
	)?;
	verify_eq!(report.claim.kind(), PassClaim::NumericalRounding)?;
	verify_eq!(graph.program().oracle_bank().len(), 1)?;
	drop(graph);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn unresolved_checked_operands_decline_a_cost_comparison_after_cleanup() -> Result<()> {
	let opts = options(CostProfile::default())?;
	let ledger = BudgetLedger::new(opts.limits());
	let source = compile(DYNAMIC, &ledger)?;
	let (source, _, input) = source.into_parts();
	let storage = ledger.reserve(crate::BudgetCategory::Provenance, 0, 0)?;
	let graph = source.optimize_structured_admitted(&opts, &ledger, input, storage)?;
	let report = graph.report();
	verify_true!(report.exact.is_none())?;
	verify_true!(
		report
			.skipped
			.contains(&crate::TargetSkippedStage::StaticCostComparison)
	)?;
	verify_eq!(report.terminal.as_ref().or_fail()?.rewrites().len(), 1)?;
	verify_eq!(graph.program().oracle_bank().len(), 1)
}

#[gtest]
fn distributed_deployments_skip_cleanup_even_when_only_the_input_fits() -> Result<()> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, true, false, 0, 2, 2)?;
	let opts = TargetOptions::default_for(OptimizationTarget::once(
		deployment,
		CostProfile::CliffordTV2,
	)?);
	let input = Program::<Constructed>::parse(MIXED, "forecast.qasm")?.verify()?;
	let input_work = u64::try_from(input.storage_walk_work())?;
	let opts = opts.with_limits(crate::OptimizationLimits::new(input_work, 1_000_000)?);
	let ledger = BudgetLedger::new(opts.limits());
	let source = baseline(input, &ledger)?;
	let snapshot = source.program().ssa().snapshot();
	let work = ledger.usage().work;
	verify_eq!(work, input_work)?;
	let (source, _, input) = source.into_parts();
	let storage = ledger.reserve(crate::BudgetCategory::Provenance, 0, 0)?;
	let graph = source.optimize_structured_admitted(&opts, &ledger, input, storage)?;
	let report = graph.report();
	verify_eq!(report.status, crate::TerminalStatus::Complete)?;
	verify_true!(
		report
			.skipped
			.contains(&crate::TargetSkippedStage::UnknownCommunication)
	)?;
	verify_eq!(graph.program().ssa().snapshot(), snapshot)?;
	verify_eq!(ledger.usage().work, work)
}
