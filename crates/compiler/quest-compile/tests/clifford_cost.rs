use googletest::{Result, prelude::*};
use quest_compile::{
	Angle, BudgetLedger, CliffordCost, Control, ControlState, CostComparison, CostProfile,
	DeploymentKind, DeploymentSnapshot, Error, FusionOptions, Gate, NumericalPasses,
	OptimizationLimits, OptimizationTarget, QuantumRegionBuilder, RegionPlan,
};

fn target() -> quest_compile::Result<OptimizationTarget> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, false, false, 0, 1, 8)?;
	OptimizationTarget::once(deployment, CostProfile::CliffordTV2)
}

fn metrics(plan: &RegionPlan) -> quest_compile::Result<[u64; 5]> {
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let forecast = target()?.forecast(plan, &ledger)?;
	let cost = forecast.clifford().ok_or(Error::InvalidId)?;
	Ok([
		cost.t_count(),
		cost.t_depth(),
		cost.multi_qubit_count(),
		cost.dependency_depth(),
		cost.total_operations(),
	])
}

fn gates(sequence: &[(Gate, usize)]) -> quest_compile::Result<RegionPlan> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	for (gate, wire) in sequence {
		let qubit = builder.qubit(*wire)?;
		if *gate == Gate::Swap {
			builder.gate(Gate::Swap, &[qubit, builder.qubit(2)?], &[])?;
		} else {
			builder.gate(gate.clone(), &[qubit], &[])?;
		}
	}
	builder.finish()?.bind(&[])?.plan()
}

#[gtest]
fn empty_plan_has_zero_cost() -> Result<()> {
	expect_eq!(metrics(&gates(&[])?)?, [0; 5]);
	Ok(())
}

#[gtest]
fn t_depth_crosses_explicit_edges_and_can_follow_a_shorter_path() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let (a, b, c) = (builder.qubit(0)?, builder.qubit(1)?, builder.qubit(2)?);
	// The explicit edge makes the schedule differ from occurrence order.
	let bridge = builder.gate(Gate::H, &[b], &[])?;
	let first = builder.gate(Gate::T, &[a], &[])?;
	builder.depend(first, bridge)?;
	builder.gate(Gate::H, &[c], &[])?;
	builder.gate(Gate::H, &[c], &[])?;
	builder.gate(Gate::H, &[c], &[])?;
	// The longer H-H-H path sets total depth. The T-H path sets T-depth.
	builder.gate(Gate::Swap, &[b, c], &[])?;
	builder.gate(Gate::Tdg, &[c], &[])?;
	let region = builder.finish()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let cost = CliffordCost::from_region(&region, &ledger)?;
	expect_eq!((cost.t_depth(), cost.dependency_depth()), (2, 5));
	let plan = region.bind(&[])?.plan()?;
	expect_eq!(metrics(&plan)?, [2, 2, 1, 5, 7]);
	Ok(())
}

#[gtest]
fn parallel_measurements_have_depth_one_through_binding_and_fusion() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(16, 16)?;
	let mut measured = Vec::new();
	for wire in 0..16 {
		measured.push(builder.measure(builder.qubit(wire)?, builder.bit(wire)?)?);
	}
	let region = builder.finish()?;
	expect_eq!(region.dependency_depth(), 1);
	for &[before, after] in measured.array_windows() {
		expect_true!(region.has_dependency(before, after)?);
	}
	let bound = region.bind(&[])?;
	expect_eq!(bound.dependency_depth(), 1);
	let plan = bound.clone().plan()?;
	expect_eq!(plan.dependency_depth(), 1);
	expect_eq!(plan.stochastic_order(), measured);
	let (fused, report) = bound.fuse(FusionOptions::default())?;
	expect_eq!((report.before_depth, report.after_depth), (1, 1));
	expect_eq!(fused.dependency_depth(), 1);
	expect_eq!(fused.stochastic_order(), measured);
	Ok(())
}

#[gtest]
fn sampling_edges_still_consume_the_full_depth_walk_budget() -> Result<()> {
	// Both graphs have three instructions and two edges.
	let baseline = BudgetLedger::new(OptimizationLimits::default());
	CliffordCost::from_plan(
		&gates(&[(Gate::T, 0), (Gate::H, 0), (Gate::Tdg, 0)])?,
		&baseline,
	)?;
	let used = baseline.usage();
	let mut builder = QuantumRegionBuilder::new(3, 3)?;
	for wire in 0..3 {
		builder.measure(builder.qubit(wire)?, builder.bit(wire)?)?;
	}
	let region = builder.finish()?;
	let exact = BudgetLedger::new(OptimizationLimits::new(used.work, used.peak_bytes)?);
	expect_eq!(
		CliffordCost::from_region(&region, &exact)?.dependency_depth(),
		1
	);
	expect_eq!(exact.usage(), used);
	let short = BudgetLedger::new(OptimizationLimits::new(
		used.work.saturating_sub(1),
		used.peak_bytes,
	)?);
	expect_true!(matches!(
		CliffordCost::from_region(&region, &short),
		Err(Error::WorkLimit)
	));
	expect_eq!(short.usage().retained_bytes, 0);
	let short = BudgetLedger::new(OptimizationLimits::new(
		used.work,
		used.peak_bytes.saturating_sub(1),
	)?);
	expect_true!(matches!(
		CliffordCost::from_region(&region, &short),
		Err(Error::StorageLimit)
	));
	expect_eq!(short.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn disjoint_measure_t_h_measure_circuits_share_one_t_layer() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(16, 32)?;
	for (wire, output) in (0..16).zip(16..32) {
		let q = builder.qubit(wire)?;
		builder.measure(q, builder.bit(wire)?)?;
		builder.gate(Gate::T, &[q], &[])?;
		builder.gate(Gate::H, &[q], &[])?;
		builder.measure(q, builder.bit(output)?)?;
	}
	let region = builder.finish()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let unbound = CliffordCost::from_region(&region, &ledger)?;
	expect_eq!(region.dependency_depth(), 4);
	let bound = region.bind(&[])?;
	expect_eq!(bound.dependency_depth(), 4);
	let plan = CliffordCost::from_plan(&bound.clone().plan()?, &ledger)?;
	// Retain the explicit T gates so all three scores describe the same instructions.
	let (fused, _) = bound.fuse(FusionOptions {
		max_fused_operations: 1,
		..FusionOptions::default()
	})?;
	expect_eq!(fused.dependency_depth(), 4);
	for cost in [unbound, plan, CliffordCost::from_fused(&fused, &ledger)?] {
		expect_eq!(cost.dependency_depth(), 4);
		expect_eq!((cost.t_count(), cost.t_depth()), (16, 1));
	}
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn t_depth_follows_classical_dependencies_but_ignores_sampling_order() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(3, 1)?;
	let (first, measured, last) = (builder.qubit(0)?, builder.qubit(1)?, builder.qubit(2)?);
	let flag = builder.bit(0)?;
	builder.gate(Gate::T, &[first], &[])?;
	builder.reset(first)?;
	builder.measure(measured, flag)?;
	builder.gate_if(flag, true, Gate::H, &[last], &[])?;
	builder.gate(Gate::Tdg, &[last], &[])?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	expect_eq!(metrics(&plan)?, [2, 1, 0, 3, 5]);
	Ok(())
}

#[gtest]
fn mixed_circuits_count_only_explicit_t_gates_and_include_all_gate_controls() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let (a, b, c) = (builder.qubit(0)?, builder.qubit(1)?, builder.qubit(2)?);
	builder.gate(Gate::Rz(Angle::pi(1, 4)?), &[a], &[])?;
	builder.gate(Gate::Tdg, &[b], &[Control::new(a, ControlState::Zero)])?;
	builder.gate(
		Gate::X,
		&[c],
		&[
			Control::new(a, ControlState::One),
			Control::new(b, ControlState::Zero),
		],
	)?;
	builder.barrier(&[])?;
	builder.gate(Gate::Id, &[a], &[])?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	expect_eq!(metrics(&plan)?, [1, 1, 2, 5, 5]);
	Ok(())
}

#[gtest]
fn each_field_breaks_ties_in_priority_order() -> Result<()> {
	use Gate::{H, Swap, T};
	let target = target()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let cases: &[(&[_], &[_])] = &[
		(&[(Swap, 0), (Swap, 0)], &[(T, 0)]),
		(&[(T, 0), (T, 1), (Swap, 0)], &[(T, 0), (T, 0)]),
		(&[(H, 0), (H, 0)], &[(Swap, 0)]),
		(&[(H, 0), (H, 1), (H, 2)], &[(H, 0), (H, 0)]),
		(&[(H, 0)], &[(H, 0), (H, 1)]),
	];
	for (better, worse) in cases {
		let a = target.forecast(&gates(better)?, &ledger)?;
		let b = target.forecast(&gates(worse)?, &ledger)?;
		expect_eq!(target.compare(&a, &b)?, CostComparison::Better);
		expect_eq!(target.compare(&b, &a)?, CostComparison::Worse);
		expect_eq!(target.compare(&a, &a)?, CostComparison::Equal);
	}
	Ok(())
}

#[gtest]
fn depth_walk_reserves_work_and_releases_scratch_on_the_shared_ledger() -> Result<()> {
	let plan = gates(&[(Gate::T, 0), (Gate::H, 0), (Gate::Tdg, 0)])?;
	let target = target()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let _forecast = target.forecast(&plan, &ledger)?;
	let used = ledger.usage();
	expect_gt!(used.work, 0);
	expect_eq!(used.retained_bytes, 0);
	let work = BudgetLedger::new(OptimizationLimits::new(
		used.work.saturating_sub(1),
		used.peak_bytes,
	)?);
	expect_true!(matches!(
		target.forecast(&plan, &work),
		Err(Error::WorkLimit)
	));
	expect_eq!(work.usage().retained_bytes, 0);
	let storage = BudgetLedger::new(OptimizationLimits::new(
		used.work,
		used.peak_bytes.saturating_sub(1),
	)?);
	expect_true!(matches!(
		target.forecast(&plan, &storage),
		Err(Error::StorageLimit)
	));
	expect_eq!(storage.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn parallel_layers_accumulate_their_independent_critical_paths() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let layer = proptest::array::uniform3(proptest::collection::vec(0u8..3, 0..6));
	runner.run(&proptest::collection::vec(layer, 0..6), |layers| {
		let mut builder = QuantumRegionBuilder::new(3, 0)?;
		let (mut total, mut depth, mut t_count, mut t_depth) = (0u64, 0u64, 0u64, 0u64);
		for layer in layers {
			let mut longest = 0;
			let mut most_t = 0;
			for (wire, sequence) in layer.into_iter().enumerate() {
				let length = u64::try_from(sequence.len())?;
				let ts = u64::try_from(sequence.iter().filter(|&&gate| gate != 0).count())?;
				longest = longest.max(length);
				most_t = most_t.max(ts);
				total = total.saturating_add(length);
				t_count = t_count.saturating_add(ts);
				for kind in sequence {
					let gate = match kind {
						0 => Gate::H,
						1 => Gate::T,
						_ => Gate::Tdg,
					};
					builder.gate(gate, &[builder.qubit(wire)?], &[])?;
				}
			}
			// A whole-register barrier separates the parallel sequences.
			builder.barrier(&[])?;
			total = total.saturating_add(1);
			depth = depth.saturating_add(longest).saturating_add(1);
			t_depth = t_depth.saturating_add(most_t);
		}
		let plan = builder.finish()?.bind(&[])?.plan()?;
		prop_assert_eq!(metrics(&plan)?, [t_count, t_depth, 0, depth, total]);
		Ok(())
	})?;
	Ok(())
}
