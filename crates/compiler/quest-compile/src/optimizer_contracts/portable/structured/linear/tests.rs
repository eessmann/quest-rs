use super::score_graph;
use crate::{
	BudgetLedger,
	CostLabel::{Exact, Unknown, UpperBound},
	OptimizationLimits, PortableObjective, PortableScore, Program, ProgramBuilder, Verified,
};
use googletest::prelude::*;
use quest_language::{GateKind, semantic::CompileLimits};

fn score(
	program: &Program<Verified>,
	objective: PortableObjective,
	ledger: &BudgetLedger,
) -> Result<PortableScore> {
	let limits = CompileLimits::default();
	let graph = program.ssa().clone().into_linear(limits)?.verify(limits)?;
	Ok(score_graph(
		&graph,
		program.current_finite_origin(),
		program.finite_origins(),
		objective,
		ledger,
	)?)
}

#[gtest]
fn sparse_lanes_cross_a_block_edge_without_expanding_the_register() -> Result<()> {
	let mut builder = ProgramBuilder::new()?;
	let register = builder.qubit("q", 1_000_000)?;
	let first = builder.index(&register, &builder.integer::<64>(1)?)?;
	let last = builder.index(&register, &builder.integer::<64>(999_999)?)?;
	builder.gate(GateKind::T, &[], std::slice::from_ref(&last))?;
	builder.gate(GateKind::T, &[], std::slice::from_ref(&first))?;
	let condition = builder.boolean(true)?;
	builder.if_else(&condition, |_| Ok(()), |_| Ok(()))?;
	builder.gate(GateKind::Cx, &[], &[first.clone(), last])?;
	builder.gate(GateKind::Tdg, &[], &[first])?;
	let (program, _) = builder
		.finish()?
		.verify()?
		.optimize_classical(crate::classical::OptimizationLimits::default())?;
	let ledger = BudgetLedger::new(OptimizationLimits::new(10_000, 65_536)?);
	verify_eq!(
		score(&program, PortableObjective::CliffordTStructural, &ledger)?,
		PortableScore::CliffordT {
			t_count: Exact(3),
			t_depth: Exact(2),
			multi_qubit_count: Exact(1),
			dependency_depth: Exact(3),
			total_operations: Exact(4),
		}
	)?;
	Ok(())
}

fn check(program: &Program<Verified>, clifford: PortableScore) -> Result<()> {
	let PortableScore::CliffordT {
		total_operations,
		dependency_depth,
		..
	} = clifford
	else {
		return fail!("expected structural score");
	};
	for (objective, expected) in [
		(PortableObjective::CliffordTStructural, clifford),
		(
			PortableObjective::ExactReduction,
			PortableScore::ExactReduction {
				operations: total_operations,
				dependency_depth,
			},
		),
	] {
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		verify_eq!(score(program, objective, &ledger)?, expected)?;
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	Ok(())
}

fn source(text: &str) -> Result<Program<Verified>> {
	Ok(Program::<crate::Constructed>::parse(text, "score.qasm")?.verify()?)
}

#[gtest]
fn a_shared_scalar_serializes_the_lanes_but_each_target_keeps_its_own_depth() -> Result<()> {
	let program = source(
		"qubit[3] a; qubit c; qubit[3] q; t a[0]; ctrl(2) @ t a,c,q; tdg q[0]; tdg q[0]; tdg c;",
	)?;
	check(
		&program,
		PortableScore::CliffordT {
			t_count: Exact(7),
			t_depth: Exact(5),
			multi_qubit_count: Exact(3),
			dependency_depth: Exact(5),
			total_operations: Exact(7),
		},
	)
}

#[gtest]
fn a_branch_bounds_each_count_by_its_larger_arm() -> Result<()> {
	let program = source(
		"input bool b; qubit[2] q; h q[0]; if (b) { t q; } else { cx q[0], q[1]; } h q[1];",
	)?;
	check(
		&program,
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
fn reachable_calls_powers_and_loops_prevent_whole_execution_counts() -> Result<()> {
	for text in [
		"input int n; qubit q; pow(n) @ t q;",
		"gate turn q { t q; } qubit q; turn q;",
		"qubit q; for int i in [0:99] { t q; }",
	] {
		check(
			&source(text)?,
			PortableScore::CliffordT {
				t_count: Unknown,
				t_depth: Unknown,
				multi_qubit_count: Unknown,
				dependency_depth: Unknown,
				total_operations: Unknown,
			},
		)?;
	}
	Ok(())
}

#[gtest]
fn disjoint_measurements_share_a_layer_and_only_repeated_bit_writes_join_paths() -> Result<()> {
	let program = source(
		"qubit[3] q; bit[2] b; t q[0]; b[0]=measure q[0]; b[1]=measure q[1]; b[0]=measure q[2]; tdg q[2]; reset q;",
	)?;
	check(
		&program,
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: Exact(2),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(5),
			total_operations: Exact(8),
		},
	)
}

#[gtest]
fn counts_survive_when_indirect_or_promoted_measurement_destinations_obscure_depth() -> Result<()> {
	for text in [
		"qubit[2] q; bit b = measure q[0]; b = measure q[1];",
		"qubit[2] q; bit b; b = measure q[0]; rx(float(uint[1](b))) q[1];",
		"qubit[2] q; bit b; bit copy; b = measure q[0]; copy=b; reset q[1];",
	] {
		check(
			&source(text)?,
			PortableScore::CliffordT {
				t_count: Exact(0),
				t_depth: Unknown,
				multi_qubit_count: Exact(0),
				dependency_depth: Unknown,
				total_operations: Exact(2),
			},
		)?;
	}
	Ok(())
}

#[gtest]
fn checked_indices_keep_their_counts_and_only_resolved_selections_carry_depth() -> Result<()> {
	let dynamic = source("input int i; qubit[3] q; t q[i]; t q[0];")?;
	check(
		&dynamic,
		PortableScore::CliffordT {
			t_count: Exact(2),
			t_depth: Unknown,
			multi_qubit_count: Exact(0),
			dependency_depth: Unknown,
			total_operations: Exact(2),
		},
	)?;

	// A negative index stays checked even when the index is a known
	// constant. Restoring the register must not hide the direct store.
	let (resolved, _) = source(
		"qubit[3] q; qubit[2] r; bit b; t q[0]; b=measure q[0]; b=measure q[-1]; ctrl @ t q[-1],r; tdg r[1];",
	)?.optimize_classical(crate::classical::OptimizationLimits::default())?;
	check(
		&resolved,
		PortableScore::CliffordT {
			t_count: Exact(4),
			t_depth: Exact(4),
			multi_qubit_count: Exact(2),
			dependency_depth: Exact(6),
			total_operations: Exact(6),
		},
	)
}

#[gtest]
fn barriers_join_their_operands_and_wireless_phase_has_its_own_layer() -> Result<()> {
	let program = source(
		"qubit[3] q; t q[0]; barrier q[0],q[1]; tdg q[1]; t q[2]; tdg q[2]; barrier q; t q[2]; barrier; tdg q[0]; gphase(0.25);",
	)?;
	check(
		&program,
		PortableScore::CliffordT {
			t_count: Exact(6),
			t_depth: Exact(4),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(7),
			total_operations: Exact(10),
		},
	)
}

#[gtest]
fn matrices_and_channels_each_join_their_wires_once() -> Result<()> {
	let mut builder = ProgramBuilder::new()?;
	let a = builder.qubit("a", 1)?;
	let b = builder.qubit("b", 1)?;
	let policy = crate::MatrixPolicy::default();
	let x = crate::BoundGate::X.matrix(policy)?;
	builder.gate(GateKind::T, &[], std::slice::from_ref(&a))?;
	builder.matrix(x.clone(), std::slice::from_ref(&b), &[(a, false)])?;
	builder.channel(vec![x], std::slice::from_ref(&b), 1e-12, policy)?;
	builder.gate(GateKind::Tdg, &[], &[b])?;
	check(
		&builder.finish()?.verify()?,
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
fn explicit_dependencies_require_the_current_finite_snapshot() -> Result<()> {
	let mut region = crate::QuantumRegionBuilder::new(2, 0)?;
	let first = region.gate(crate::Gate::T, &[region.qubit(0)?], &[])?;
	let last = region.gate(crate::Gate::T, &[region.qubit(1)?], &[])?;
	region.depend(first, last)?;
	let bound = region.finish()?.bind(&[])?;
	let current = Program::from_bound_region(bound.clone())?.verify()?;
	let mut embedded = ProgramBuilder::new()?;
	let wires = [embedded.qubit("a", 1)?, embedded.qubit("b", 1)?];
	embedded.region(bound, &wires, &[])?;
	for (program, depth) in [(current, Exact(2)), (embedded.finish()?.verify()?, Unknown)] {
		check(
			&program,
			PortableScore::CliffordT {
				t_count: Exact(2),
				t_depth: depth,
				multi_qubit_count: Exact(0),
				dependency_depth: depth,
				total_operations: Exact(2),
			},
		)?;
	}
	Ok(())
}

#[gtest]
fn broadcast_scratch_fits_the_exact_limits_and_is_released_on_either_shortfall() -> Result<()> {
	let program = source("qubit[16] q; bit[16] b; b=measure q; t q; b=measure q;")?;
	let limits = CompileLimits::default();
	let graph = program.ssa().clone().into_linear(limits)?.verify(limits)?;
	let evaluate = |ledger| {
		score_graph(
			&graph,
			None,
			Some(std::iter::empty()),
			PortableObjective::ExactReduction,
			ledger,
		)
	};
	let baseline = BudgetLedger::new(OptimizationLimits::default());
	let expected = PortableScore::ExactReduction {
		operations: Exact(48),
		dependency_depth: Exact(3),
	};
	verify_eq!(evaluate(&baseline)?, expected)?;
	let used = baseline.usage();
	verify_eq!(used.retained_bytes, 0)?;
	let exact = BudgetLedger::new(OptimizationLimits::new(used.work, used.peak_bytes)?);
	verify_eq!(evaluate(&exact)?, expected)?;
	verify_eq!(exact.usage(), used)?;
	let short_work = BudgetLedger::new(OptimizationLimits::new(
		used.work.saturating_sub(1),
		used.peak_bytes,
	)?);
	verify_true!(matches!(
		evaluate(&short_work),
		Err(crate::Error::WorkLimit)
	))?;
	verify_eq!(short_work.usage().retained_bytes, 0)?;
	let short_storage = BudgetLedger::new(OptimizationLimits::new(
		used.work,
		used.peak_bytes.saturating_sub(1),
	)?);
	verify_true!(matches!(
		evaluate(&short_storage),
		Err(crate::Error::StorageLimit)
	))?;
	verify_eq!(short_storage.usage().retained_bytes, 0)
}
