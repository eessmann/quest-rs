use googletest::{Result, prelude::*};
use quest_compile::{
	ArtifactLimits, BeamOptions, Constructed,
	CostLabel::{self, Exact, Unknown, UpperBound},
	Gate, PortableObjective, PortableOptimizer, PortableOptions, PortableScore, Program,
	ProgramBuilder, QuantumRegionBuilder, Verified,
};
use std::fmt::Write;

fn expect_scores(
	source: &str,
	operations: CostLabel,
	depth: CostLabel,
	clifford: PortableScore,
) -> Result<()> {
	let verified = Program::<Constructed>::parse(source, "scores.qasm")?.verify()?;
	expect_verified_scores(&verified, operations, depth, clifford)
}

fn expect_verified_scores(
	verified: &Program<Verified>,
	operations: CostLabel,
	depth: CostLabel,
	clifford: PortableScore,
) -> Result<()> {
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

#[gtest]
fn measurements_of_disjoint_qubits_into_one_bit_connect_two_t_layers() -> Result<()> {
	expect_scores(
		"qubit[2] q; bit b; t q[0]; b = measure q[0]; b = measure q[1]; tdg q[1];",
		Exact(4),
		Exact(4),
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: Exact(2),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(4),
			total_operations: Exact(4),
		},
	)
}

#[gtest]
fn independent_measurement_destinations_share_a_layer_within_one_register() -> Result<()> {
	expect_scores(
		"qubit[2] q; bit[2] b; b[1] = measure q[0]; b[0] = measure q[1];",
		Exact(2),
		Exact(1),
		PortableScore::CliffordT {
			t_count: Exact(0),
			t_depth: Exact(0),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(1),
			total_operations: Exact(2),
		},
	)
}

#[gtest]
fn promoted_measurement_destinations_do_not_prove_independence() -> Result<()> {
	expect_scores(
		"qubit[2] q; bit b = measure q[0]; b = measure q[1];",
		Exact(2),
		Unknown,
		PortableScore::CliffordT {
			t_count: Exact(0),
			t_depth: Unknown,
			multi_qubit_count: Exact(0),
			dependency_depth: Unknown,
			total_operations: Exact(2),
		},
	)
}

#[gtest]
fn imported_measurements_writing_the_same_bit_share_a_classical_dependency() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 1)?;
	builder.measure(builder.qubit(0)?, builder.bit(0)?)?;
	builder.measure(builder.qubit(1)?, builder.bit(0)?)?;
	let region = builder.finish()?;
	let verified = Program::from_region(region.clone(), &[])?.verify()?;
	expect_verified_scores(
		&verified,
		Exact(2),
		Exact(2),
		PortableScore::CliffordT {
			t_count: Exact(0),
			t_depth: Exact(0),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(2),
			total_operations: Exact(2),
		},
	)?;

	let mut program = ProgramBuilder::new()?;
	let wires = [program.qubit("a", 1)?, program.qubit("b", 1)?];
	let zero = program.bitstring::<1>("0")?;
	let bit = program.local("result", &zero)?;
	program.region(region.bind(&[])?, &wires, &[bit])?;
	expect_verified_scores(
		&program.finish()?.verify()?,
		Exact(2),
		Unknown,
		PortableScore::CliffordT {
			t_count: Exact(0),
			t_depth: Unknown,
			multi_qubit_count: Exact(0),
			dependency_depth: Unknown,
			total_operations: Exact(2),
		},
	)
}

fn expect_t_pair(program: &Program<Verified>, depth: CostLabel) -> Result<()> {
	expect_verified_scores(
		program,
		Exact(2),
		depth,
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: depth,
			multi_qubit_count: Exact(0),
			dependency_depth: depth,
			total_operations: Exact(2),
		},
	)
}

#[gtest]
fn explicit_dependencies_need_the_matching_import_snapshot() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let last = builder.gate(Gate::T, &[builder.qubit(0)?], &[])?;
	let first = builder.gate(Gate::T, &[builder.qubit(1)?], &[])?;
	builder.depend(first, last)?;
	let bound = builder.finish()?.bind(&[])?;
	let verified = Program::from_bound_region(bound.clone())?.verify()?;
	expect_t_pair(&verified, Exact(2))?;

	let limits = ArtifactLimits::default();
	let encoded = verified.compile()?.export_compiled(limits)?;
	let loaded = Program::load_compiled(&encoded, limits)?.into_verified();
	expect_t_pair(&loaded, Unknown)?;

	let mut embedded = ProgramBuilder::new()?;
	let wires = [embedded.qubit("a", 1)?, embedded.qubit("b", 1)?];
	embedded.region(bound, &wires, &[])?;
	expect_t_pair(&embedded.finish()?.verify()?, Unknown)
}

#[gtest]
fn an_embedded_fragment_with_only_wire_dependencies_retains_exact_depths() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	builder.gate(Gate::T, &[builder.qubit(0)?], &[])?;
	builder.gate(Gate::T, &[builder.qubit(1)?], &[])?;
	let mut embedded = ProgramBuilder::new()?;
	let wires = [embedded.qubit("a", 1)?, embedded.qubit("b", 1)?];
	embedded.region(builder.finish()?.bind(&[])?, &wires, &[])?;
	expect_t_pair(&embedded.finish()?.verify()?, Exact(1))
}

#[gtest]
fn a_rewrite_cannot_inherit_depth_from_the_original_dependency_graph() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let a = builder.qubit(0)?;
	let b = builder.qubit(1)?;
	builder.gate(Gate::H, &[a], &[])?;
	builder.gate(Gate::H, &[a], &[])?;
	let first = builder.gate(Gate::T, &[a], &[])?;
	let last = builder.gate(Gate::T, &[b], &[])?;
	builder.depend(first, last)?;
	let verified = Program::from_region(builder.finish()?, &[])?.verify()?;
	let (changed, report) =
		verified.optimize_quantum(quest_compile::StructuredQuantumOptions::default())?;
	expect_eq!(report.inverse_pairs, 1);
	expect_t_pair(&changed, Unknown)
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
fn a_barrier_without_operands_connects_t_layers_across_the_register() -> Result<()> {
	expect_scores(
		"qubit[2] q; t q[0]; barrier; tdg q[1];",
		Exact(3),
		Exact(3),
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: Exact(2),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(3),
			total_operations: Exact(3),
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
fn exact_reduction_requires_work_for_the_initial_finite_depth_walk() -> Result<()> {
	use quest_compile::{CompilerError, Error, OptimizationLimits};
	let mut builder = QuantumRegionBuilder::new(2, 1)?;
	builder.measure(builder.qubit(0)?, builder.bit(0)?)?;
	builder.gate_if(builder.bit(0)?, true, Gate::T, &[builder.qubit(1)?], &[])?;
	let region = builder.finish()?;
	let options = PortableOptions::default().with_objective(PortableObjective::ExactReduction);
	let input_only =
		|work| OptimizationLimits::new(work, OptimizationLimits::default().max_bytes());
	let initial = PortableOptimizer::from_region(region.clone(), options.clone())?;
	let limits = input_only(initial.ledger().usage().work)?;
	let unbound =
		PortableOptimizer::from_region(region.clone(), options.clone().with_limits(limits))?;
	expect_true!(matches!(
		unbound.search(BeamOptions::default()),
		Err(CompilerError::Semantic(Error::WorkLimit))
	));

	let bound = region.bind(&[])?;
	let initial = PortableOptimizer::from_bound(bound.clone(), options.clone())?;
	let limits = input_only(initial.ledger().usage().work)?;
	let optimizer = PortableOptimizer::from_bound(bound, options.with_limits(limits))?;
	expect_true!(matches!(
		optimizer.search(BeamOptions::default()),
		Err(CompilerError::Semantic(Error::WorkLimit))
	));
	Ok(())
}

#[gtest]
fn structured_scoring_charges_work_and_releases_temporary_storage() -> Result<()> {
	let verified = Program::<Constructed>::parse("qubit[16] q; t q;", "lanes.qasm")?.verify()?;
	expect_scoring_limits(&verified, PortableObjective::CliffordTStructural)?;
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let first = builder.gate(Gate::T, &[builder.qubit(0)?], &[])?;
	let last = builder.gate(Gate::T, &[builder.qubit(1)?], &[])?;
	builder.depend(first, last)?;
	let imported = Program::from_region(builder.finish()?, &[])?.verify()?;
	expect_scoring_limits(&imported, PortableObjective::ExactReduction)?;
	expect_scoring_limits(&imported, PortableObjective::CliffordTStructural)
}

fn expect_scoring_limits(verified: &Program<Verified>, objective: PortableObjective) -> Result<()> {
	use quest_compile::{CompilerError, Error, OptimizationLimits};
	let optimizer = |limits| {
		let options = PortableOptions::default()
			.with_objective(objective)
			.with_limits(limits);
		PortableOptimizer::from_verified(verified.clone(), options)
	};
	let admitted = optimizer(OptimizationLimits::default())?;
	let input = admitted.ledger().usage();
	let baseline = admitted.search(BeamOptions::default())?;
	let used = baseline.budget();
	let ledger = baseline.ledger().clone();
	expect_gt!(used.peak_bytes, used.retained_bytes);
	drop(baseline);
	expect_eq!(ledger.usage().retained_bytes, 0);
	let exact = optimizer(OptimizationLimits::new(used.work, used.peak_bytes)?)?
		.search(BeamOptions::default())?;
	expect_eq!(exact.budget(), used);
	// Scoring the input is mandatory. Limit the search to input admission
	// so the first score itself cannot fit.
	expect_true!(matches!(
		optimizer(OptimizationLimits::new(input.work, used.peak_bytes)?)?
			.search(BeamOptions::default()),
		Err(CompilerError::Semantic(Error::WorkLimit))
	));
	expect_true!(matches!(
		optimizer(OptimizationLimits::new(used.work, input.peak_bytes)?)?
			.search(BeamOptions::default()),
		Err(CompilerError::Semantic(Error::StorageLimit))
	));
	Ok(())
}

#[gtest]
fn a_global_phase_with_two_controls_counts_as_one_multi_qubit_gate() -> Result<()> {
	use quest_compile::{Angle, Control, ControlState};
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let controls = [
		Control::new(builder.qubit(0)?, ControlState::One),
		Control::new(builder.qubit(1)?, ControlState::Zero),
	];
	builder.global_phase(Angle::pi(1, 4)?, &controls)?;
	let region = builder.finish()?;
	let bound = region.clone().bind(&[])?;
	let options = PortableOptions::default().with_objective(PortableObjective::CliffordTStructural);
	let expected = PortableScore::CliffordT {
		t_count: Exact(0),
		t_depth: Exact(0),
		multi_qubit_count: Exact(1),
		dependency_depth: Exact(1),
		total_operations: Exact(1),
	};
	let finite =
		PortableOptimizer::from_region(region, options.clone())?.search(BeamOptions::default())?;
	let bound_score =
		PortableOptimizer::from_bound(bound.clone(), options)?.search(BeamOptions::default())?;
	for report in [finite.report(), bound_score.report()] {
		expect_eq!(report.before_score(), Some(expected));
		expect_eq!(report.after_score(), Some(expected));
	}
	let imported = Program::from_bound_region(bound)?.verify()?;
	expect_verified_scores(&imported, Exact(1), Exact(1), expected)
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
