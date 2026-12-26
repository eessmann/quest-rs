use googletest::{Result, prelude::*};
use quest_compile::{
	BeamOptions, Constructed,
	CostLabel::{self, Exact, Unknown, UpperBound},
	PortableObjective, PortableOptimizer, PortableOptions, PortableScore, Program,
};
use std::fmt::Write;

fn expect_scores(
	source: &str,
	operations: CostLabel,
	depth: CostLabel,
	clifford: PortableScore,
) -> Result<()> {
	let verified = Program::<Constructed>::parse(source, "scores.qasm")?.verify()?;
	for (objective, expected) in [
		(
			PortableObjective::ExactReduction,
			PortableScore::ExactReduction {
				operations,
				dependency_depth: depth,
			},
		),
		(PortableObjective::CliffordTStructural, clifford),
	] {
		let options = PortableOptions::default().with_objective(objective);
		let outcome = PortableOptimizer::from_verified(verified.clone(), options)?
			.search(BeamOptions::default())?;
		expect_eq!(outcome.report().before_score(), Some(expected));
		expect_eq!(outcome.report().after_score(), Some(expected));
	}
	Ok(())
}

const PARALLEL_T: PortableScore = PortableScore::CliffordT {
	t_count: Exact(16),
	t_depth: Exact(1),
	multi_qubit_count: Exact(0),
	dependency_depth: Exact(1),
	total_operations: Exact(16),
};

#[gtest]
fn independent_t_gates_share_a_layer() -> Result<()> {
	let mut source = String::from("qubit[16] q;");
	for wire in 0..16 {
		write!(source, "t q[{wire}];")?;
	}
	expect_scores(&source, Exact(16), Exact(1), PARALLEL_T)
}

#[gtest]
fn t_on_a_register_counts_every_lane() -> Result<()> {
	expect_scores("qubit[16] q; t q;", Exact(16), Exact(1), PARALLEL_T)
}

const UNKNOWN_SCORE: PortableScore = PortableScore::CliffordT {
	t_count: Unknown,
	t_depth: Unknown,
	multi_qubit_count: Unknown,
	dependency_depth: Unknown,
	total_operations: Unknown,
};

#[gtest]
fn loop_cost_is_unknown_instead_of_one_iteration() -> Result<()> {
	expect_scores(
		"qubit q; for int i in [0:99] { t q; }",
		Unknown,
		Unknown,
		UNKNOWN_SCORE,
	)
}

#[gtest]
fn inconclusive_scores_retain_the_incumbent_and_its_claim() -> Result<()> {
	let verified = Program::<Constructed>::parse(
		"qubit q; for int i in [0:99] { h q; h q; t q; }",
		"loop.qasm",
	)?
	.verify()?;
	let snapshot = verified.ssa().snapshot();
	let (_, rewrite) = verified
		.clone()
		.optimize_quantum(quest_compile::StructuredQuantumOptions::default())?;
	expect_gt!(rewrite.inverse_pairs, 0);
	for objective in [
		PortableObjective::ExactReduction,
		PortableObjective::CliffordTStructural,
	] {
		let options = PortableOptions::default().with_objective(objective);
		let outcome = PortableOptimizer::from_verified(verified.clone(), options)?
			.search(BeamOptions::default())?;
		let report = outcome.report();
		expect_eq!(outcome.value().ssa().snapshot(), snapshot);
		expect_eq!(report.admitted(), 0);
		expect_true!(report.selected_steps().is_empty());
		expect_eq!(report.claim().input(), report.claim().output());
		expect_eq!(report.before_score(), report.after_score());
	}
	Ok(())
}

#[gtest]
fn sampling_order_adds_no_depth_across_register_lanes() -> Result<()> {
	expect_scores(
		"qubit[16] q; bit[16] a; bit[16] b; a = measure q; t q; h q; b = measure q;",
		Exact(64),
		Exact(4),
		PortableScore::CliffordT {
			t_count: Exact(16),
			t_depth: Exact(1),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(4),
			total_operations: Exact(64),
		},
	)
}

#[gtest]
fn a_barrier_propagates_every_incoming_wire_to_every_outgoing_wire() -> Result<()> {
	expect_scores(
		"qubit[3] q; t q[0]; h q[1]; barrier q; tdg q[2];",
		Exact(4),
		Exact(3),
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: Exact(2),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(3),
			total_operations: Exact(4),
		},
	)
}

#[gtest]
fn unexpanded_operations_do_not_claim_a_single_execution() -> Result<()> {
	for source in [
		"gate turn q { t q; } qubit q; turn q; turn q;",
		"input int n; qubit q; pow(n) @ t q;",
	] {
		expect_scores(source, Unknown, Unknown, UNKNOWN_SCORE)?;
	}
	Ok(())
}

#[gtest]
fn conditional_counts_bound_each_figure_by_its_larger_arm() -> Result<()> {
	expect_scores(
		"input bool b; qubit[2] q; h q[0]; if (b) { t q; } else { cx q[0], q[1]; } h q[1];",
		UpperBound(4),
		Unknown,
		PortableScore::CliffordT {
			t_count: UpperBound(2),
			t_depth: Unknown,
			multi_qubit_count: UpperBound(1),
			dependency_depth: Unknown,
			total_operations: UpperBound(4),
		},
	)
}

#[gtest]
fn comparisons_require_a_proof_at_the_first_differing_figure() -> Result<()> {
	use std::cmp::Ordering::{Equal, Greater, Less};
	let reduction = |operations, dependency_depth| PortableScore::ExactReduction {
		operations,
		dependency_depth,
	};
	let incumbent = reduction(Exact(4), Exact(3));
	let cheaper = reduction(UpperBound(3), Unknown);
	expect_eq!(incumbent.compare(incumbent)?, Some(Equal));
	expect_eq!(cheaper.compare(incumbent)?, Some(Less));
	expect_eq!(incumbent.compare(cheaper)?, Some(Greater));
	expect_eq!(
		reduction(Exact(4), UpperBound(2)).compare(incumbent)?,
		Some(Less)
	);
	expect_eq!(reduction(UpperBound(4), Exact(1)).compare(incumbent)?, None);
	expect_eq!(reduction(Unknown, Exact(1)).compare(incumbent)?, None);
	expect_eq!(UNKNOWN_SCORE.compare(PARALLEL_T)?, None);
	expect_eq!(cheaper.compare(cheaper)?, None);
	expect_true!(incumbent.compare(PARALLEL_T).is_err());
	Ok(())
}

#[gtest]
fn unresolved_measurement_feedback_keeps_counts_but_withholds_depth() -> Result<()> {
	expect_scores(
		"qubit[2] q; bit b; t q[0]; b = measure q[0]; rx(float(uint[1](b))) q[1]; t q[1];",
		Exact(4),
		Unknown,
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: Unknown,
			multi_qubit_count: Exact(0),
			dependency_depth: Unknown,
			total_operations: Exact(4),
		},
	)
}

#[gtest]
fn a_proven_reduction_updates_the_score_and_snapshot_together() -> Result<()> {
	let verified =
		Program::<Constructed>::parse("qubit q; h q; h q; t q;", "shorten.qasm")?.verify()?;
	let input = verified.ssa().snapshot();
	for objective in [
		PortableObjective::ExactReduction,
		PortableObjective::CliffordTStructural,
	] {
		let options = PortableOptions::default().with_objective(objective);
		let outcome = PortableOptimizer::from_verified(verified.clone(), options)?
			.search(BeamOptions::default())?;
		let report = outcome.report();
		let expected = |n| match objective {
			PortableObjective::ExactReduction => PortableScore::ExactReduction {
				operations: Exact(n),
				dependency_depth: Exact(n),
			},
			PortableObjective::CliffordTStructural => PortableScore::CliffordT {
				t_count: Exact(1),
				t_depth: Exact(1),
				multi_qubit_count: Exact(0),
				dependency_depth: Exact(n),
				total_operations: Exact(n),
			},
		};
		expect_eq!(report.before_score(), Some(expected(3)));
		expect_eq!(report.after_score(), Some(expected(1)));
		expect_eq!(report.admitted(), 1);
		expect_ne!(outcome.value().ssa().snapshot(), input);
		expect_eq!(
			report.claim().output(),
			quest_compile::OptimizerSnapshot::Structured(outcome.value().ssa().snapshot())
		);
	}
	Ok(())
}

#[gtest]
fn structured_scoring_charges_work_and_releases_temporary_storage() -> Result<()> {
	use quest_compile::{CompilerError, Error, OptimizationLimits};
	let verified = Program::<Constructed>::parse("qubit[16] q; t q;", "lanes.qasm")?.verify()?;
	let optimizer = |limits| {
		let options = PortableOptions::default().with_limits(limits);
		PortableOptimizer::from_verified(verified.clone(), options)
	};
	let baseline = optimizer(OptimizationLimits::default())?.search(BeamOptions::default())?;
	let used = baseline.budget();
	let ledger = baseline.ledger().clone();
	expect_gt!(used.peak_bytes, used.retained_bytes);
	drop(baseline);
	expect_eq!(ledger.usage().retained_bytes, 0);
	let exact = optimizer(OptimizationLimits::new(used.work, used.peak_bytes)?)?
		.search(BeamOptions::default())?;
	expect_eq!(exact.budget(), used);
	expect_true!(matches!(
		optimizer(OptimizationLimits::new(
			used.work.saturating_sub(1),
			used.peak_bytes
		)?)?
		.search(BeamOptions::default()),
		Err(CompilerError::Semantic(Error::WorkLimit))
	));
	expect_true!(matches!(
		optimizer(OptimizationLimits::new(
			used.work,
			used.peak_bytes.saturating_sub(1)
		)?)?
		.search(BeamOptions::default()),
		Err(CompilerError::Semantic(Error::StorageLimit))
	));
	Ok(())
}

#[gtest]
fn a_shared_scalar_control_serializes_all_broadcast_lanes() -> Result<()> {
	expect_scores(
		"qubit c; qubit[4] q; ctrl @ t c, q;",
		Exact(4),
		Exact(4),
		PortableScore::CliffordT {
			t_count: Exact(4),
			t_depth: Exact(4),
			multi_qubit_count: Exact(4),
			dependency_depth: Exact(4),
			total_operations: Exact(4),
		},
	)
}

#[gtest]
fn exhausting_work_while_scoring_a_candidate_keeps_the_input() -> Result<()> {
	let verified =
		Program::<Constructed>::parse("qubit q; h q; h q; t q;", "budget.qasm")?.verify()?;
	let snapshot = verified.ssa().snapshot();
	let baseline = PortableOptimizer::from_verified(verified.clone(), PortableOptions::default())?
		.search(BeamOptions::default())?;
	let used = baseline.budget();
	expect_eq!(baseline.report().admitted(), 1);
	let limits =
		quest_compile::OptimizationLimits::new(used.work.saturating_sub(1), used.peak_bytes)?;
	let outcome =
		PortableOptimizer::from_verified(verified, PortableOptions::default().with_limits(limits))?
			.search(BeamOptions::default())?;
	expect_eq!(outcome.stop_reason(), quest_compile::StopReason::WorkLimit);
	expect_eq!(outcome.value().ssa().snapshot(), snapshot);
	expect_eq!(outcome.report().admitted(), 0);
	expect_eq!(
		outcome.report().before_score(),
		outcome.report().after_score()
	);
	Ok(())
}
