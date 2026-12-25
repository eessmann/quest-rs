use dashu_int::IBig;
use faer::Mat;
use googletest::{Result, prelude::*};
use num_complex::Complex64;
use quest_compile::dispatch_recipe::PreparedRecipeInventory;
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::{
	Angle, ApproximationMode, BudgetCategory, BudgetLedger, CommunicationCost, Constructed,
	Control, ControlState, CostProfile, DependencyKind, DeploymentKind, DeploymentSnapshot, Gate,
	MatrixPolicy, NativeWeights, NumericalOperator, OptimizationLimits, OptimizationOptions,
	OptimizationTarget, Optimizer, OptimizerInput, OptimizerInputKind, OptimizerSnapshot,
	OracleFragment, Program, QuantumRegionBuilder, StopReason, validate_mandatory_projection,
};
use std::sync::{Arc, Barrier};

fn ratio(n: i64, d: i64) -> quest_compile::RBig {
	quest_compile::RBig::from_parts_signed(IBig::from(n), IBig::from(d))
}

#[gtest]
fn embedded_fragment_cost_uses_actual_wider_deployment() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, false, false, 0, 1, 8)?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let target = OptimizationTarget::once(deployment, CostProfile::default())?;
	expect_true!(target.forecast(&plan, &ledger).is_err());
	let cost = target
		.forecast_embedded(&plan, &ledger)?
		.native()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(cost.dispatches(), 1);
	expect_eq!(cost.state_passes(), 1);
	Ok(())
}

fn distributed_target(profile: CostProfile) -> quest_compile::Result<OptimizationTarget> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, true, false, 0, 2, 4)?;
	OptimizationTarget::new(deployment, ratio(2, 1), profile)
}

#[gtest]
fn shared_ledger_admits_categories_under_one_limit_and_releases_bytes() -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::new(6, 128)?);
	let candidate = ledger.reserve(BudgetCategory::Candidate, 2, 80)?;
	let verification = ledger.reserve(BudgetCategory::Verification, 2, 40)?;
	expect_eq!(ledger.usage().retained_bytes, 120);
	expect_eq!(ledger.usage().peak_bytes, 120);
	expect_true!(matches!(
		ledger.reserve(BudgetCategory::Frontier, 1, 9),
		Err(quest_compile::Error::StorageLimit)
	));
	drop(candidate);
	let provenance = ledger.reserve(BudgetCategory::Provenance, 2, 80)?;
	expect_eq!(ledger.usage().work, 6);
	expect_true!(matches!(
		ledger.reserve(BudgetCategory::Worker, 1, 1),
		Err(quest_compile::Error::WorkLimit)
	));
	drop(verification);
	drop(provenance);
	expect_eq!(ledger.usage().peak_bytes, 120);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn concurrent_ledger_clones_admit_only_one_retained_allowance() -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::new(10, 100)?);
	let barrier = Arc::new(Barrier::new(3));
	let (left, right, peak) = std::thread::scope(|scope| {
		let attempt = |ledger: BudgetLedger, barrier: Arc<Barrier>| {
			let lease = ledger.reserve(BudgetCategory::Candidate, 1, 80);
			barrier.wait();
			let admitted = lease.is_ok();
			barrier.wait();
			admitted
		};
		let left = scope.spawn({
			let barrier = Arc::clone(&barrier);
			let ledger = ledger.clone();
			move || attempt(ledger, barrier)
		});
		let right = scope.spawn({
			let barrier = Arc::clone(&barrier);
			let ledger = ledger.clone();
			move || attempt(ledger, barrier)
		});
		barrier.wait();
		let peak = ledger.usage().retained_bytes;
		barrier.wait();
		(left.join(), right.join(), peak)
	});
	expect_true!(left.is_ok());
	expect_true!(right.is_ok());
	expect_eq!(peak, 80);
	expect_ne!(left.unwrap_or(false), right.unwrap_or(false));
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn deployment_rejects_inconsistent_local_state_and_density_sizes() {
	expect_true!(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 1,)
			.is_err()
	);
	expect_true!(
		DeploymentSnapshot::new(
			DeploymentKind::DensityMatrix,
			2,
			false,
			true,
			false,
			0,
			2,
			4,
		)
		.is_err()
	);
	expect_true!(
		DeploymentSnapshot::new(
			DeploymentKind::DensityMatrix,
			2,
			false,
			true,
			false,
			0,
			2,
			8,
		)
		.is_ok()
	);
}

#[gtest]
fn failed_opaque_trace_spends_bounded_work_in_shared_ledger() -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::new(4, 1024)?);
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	expect_true!(CommunicationCost::from_plan(&plan, &ledger).is_err());
	expect_eq!(ledger.usage().work, 4);
	expect_true!(CommunicationCost::from_plan(&plan, &ledger).is_err());
	let small = BudgetLedger::new(OptimizationLimits::new(100_000, 128)?);
	expect_true!(matches!(
		CommunicationCost::from_plan(&plan, &small),
		Err(quest_compile::Error::StorageLimit)
	));
	expect_eq!(small.usage().work, 1);
	expect_eq!(small.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn shared_nested_oracle_trace_stops_at_work_limit_before_expansion() -> Result<()> {
	let mut base = QuantumRegionBuilder::new(1, 0)?;
	base.gate(Gate::H, &[base.qubit(0)?], &[])?;
	let mut fragment =
		OracleFragment::from_program(base.finish()?.bind(&[])?, 0.0, MatrixPolicy::default())?;
	for _ in 0..18 {
		let mut wrapper = QuantumRegionBuilder::new(1, 0)?;
		let target = wrapper.qubit(0)?;
		wrapper.oracle(&fragment, &[target], &[])?;
		wrapper.oracle(&fragment, &[target], &[])?;
		fragment = OracleFragment::from_program(
			wrapper.finish()?.bind(&[])?,
			0.0,
			MatrixPolicy::default(),
		)?;
	}
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.oracle(&fragment, &[builder.qubit(0)?], &[])?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	let ledger = BudgetLedger::new(OptimizationLimits::new(32, 1024)?);
	expect_true!(CommunicationCost::from_plan(&plan, &ledger).is_err());
	expect_eq!(ledger.usage().work, 32);
	Ok(())
}

#[gtest]
fn options_reject_invalid_global_epsilon_and_hard_limit_excess() -> Result<()> {
	let target = distributed_target(CostProfile::NativeV2(NativeWeights::default()))?;
	expect_true!(ApproximationMode::global(ratio(0, 1)).is_err());
	expect_true!(
		ApproximationMode::global(quest_compile::RBig::from_parts_signed(
			1.into(),
			(-2).into()
		))
		.is_err()
	);
	expect_true!(
		OptimizationTarget::new(
			target.deployment(),
			quest_compile::RBig::from_parts_signed(1.into(), (-2).into()),
			CostProfile::NativeV2(NativeWeights::default()),
		)
		.is_err()
	);
	expect_true!(OptimizationLimits::new(10_000_001, 256 * 1024 * 1024).is_err());
	let options = OptimizationOptions::new(
		target,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	expect_eq!(options.limits().max_work(), 10_000_000);
	Ok(())
}

#[gtest]
fn native_forecast_charges_one_dense_unitary_pair_and_every_signed_apply() -> Result<()> {
	let mut matrix = Mat::from_fn(2, 2, |row, col| Complex64::new(f64::from(row != col), 0.0));
	matrix
		.try_reserve(2, 65_536)
		.map_err(|_| std::io::Error::other("matrix fixture allocation"))?;
	let oversized = matrix.as_ptr();
	let source = NumericalOperator::from_owned(matrix)?;
	// A compact source must release the original allocation with its spare columns.
	expect_ne!(source.view().as_ptr(), oversized);
	expect_eq!(source.dimension(), 2);
	expect_eq!(source.bytes(), size_of::<[[Complex64; 4]; 2]>());
	let unitary = source.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	let build = |last| -> quest_compile::Result<_> {
		let mut builder = QuantumRegionBuilder::new(3, 0)?;
		let target = builder.qubit(0)?;
		let control = builder.qubit(2)?;
		builder.numerical(unitary.clone(), &[target], &[])?;
		for state in [ControlState::Zero, ControlState::One, last] {
			builder.numerical(unitary.clone(), &[target], &[Control::new(control, state)])?;
		}
		builder.finish()?.bind(&[])?.plan()
	};
	let plan = build(ControlState::Zero)?;
	let inventory = PreparedRecipeInventory::from_plan(&plan, true)?;
	expect_eq!(inventory.unique_matrices(), 3);
	expect_eq!(inventory.native_variants(), 2);
	expect_eq!(inventory.native_apply_calls(), 4);
	let target = distributed_target(CostProfile::NativeV2(NativeWeights::default()))?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let forecast = target.forecast(&plan, &ledger)?;
	let cost = forecast.native().ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(cost.payload_bytes(), 128);
	expect_eq!(cost.dispatches(), 4);
	expect_eq!(cost.state_passes(), 4);
	expect_eq!(cost.arithmetic(), 8);
	let changed = target.forecast(&build(ControlState::One)?, &ledger)?;
	expect_ne!(forecast.communication(), changed.communication());
	Ok(())
}

#[gtest]
fn recipe_inventory_counts_density_numerical_pass_once() -> Result<()> {
	let matrix = Mat::from_fn(2, 2, |row, col| Complex64::new(f64::from(row != col), 0.0));
	let numerical = NumericalOperator::from_view(matrix.as_ref(), MatrixPolicy::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(numerical, &[builder.qubit(0)?], &[])?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	let inventory = PreparedRecipeInventory::from_plan(&plan, true)?;
	let deployment = DeploymentSnapshot::new(
		DeploymentKind::DensityMatrix,
		1,
		false,
		false,
		false,
		0,
		1,
		4,
	)?;
	let target = OptimizationTarget::once(deployment, CostProfile::default())?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let cost = target
		.forecast(&plan, &ledger)?
		.native()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(inventory.arithmetic(), 2);
	expect_eq!(cost.payload_bytes(), 128);
	expect_eq!(cost.dispatches(), 2);
	expect_eq!(cost.state_passes(), 1);
	expect_eq!(cost.arithmetic(), 2);
	Ok(())
}

#[gtest]
fn consuming_entrypoints_preserve_input_kind_and_expose_no_search() -> Result<()> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let ideal = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let snapshot = ideal.snapshot_id();
	let result = Optimizer::from_region(ideal, &[], options.clone())?.finish_without_search();
	expect_eq!(result.input_kind(), OptimizerInputKind::Region);
	expect_eq!(result.stop_reason(), StopReason::NoSearchConfigured);
	expect_eq!(result.source_snapshot_id(), Some(snapshot));
	expect_eq!(result.claim().kind(), quest_compile::PassClaim::Unchanged);
	expect_eq!(result.claim().input(), result.claim().output());
	let executable = result.snapshot_id();
	expect_eq!(result.claim().output(), executable);
	expect_true!(result.budget().work > 0);
	match result.into_input() {
		OptimizerInput::Region { source, bound } => {
			expect_eq!(source.schedule().len(), 0);
			expect_eq!(executable, OptimizerSnapshot::Bound(bound.snapshot_id()));
			expect_eq!(bound.instructions().len(), 0);
		}
		_ => {
			expect_true!(false, "ideal input was discarded");
		}
	}
	let bound = QuantumRegionBuilder::new(1, 0)?.finish()?.bind(&[])?;
	let bound_snapshot = bound.snapshot_id();
	let result = Optimizer::from_bound(bound, options.clone())?.finish_without_search();
	expect_eq!(result.input_kind(), OptimizerInputKind::Bound);
	expect_eq!(
		result.snapshot_id(),
		OptimizerSnapshot::Bound(bound_snapshot)
	);
	let structured = Program::<Constructed>::parse("qubit q; h q;", "optimizer.qasm")?.verify()?;
	let result = Optimizer::from_verified_structured(structured, options)?.finish_without_search();
	expect_eq!(result.input_kind(), OptimizerInputKind::VerifiedStructured);
	Ok(())
}

#[gtest]
fn parallel_dependencies_preserve_each_mandatory_reason() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let a = builder.gate(Gate::H, &[q], &[])?;
	let b = builder.gate(Gate::X, &[q], &[])?;
	let edge = |kind| quest_compile::DependencyEdge {
		before: a,
		after: b,
		kind,
	};
	let explicit = edge(DependencyKind::Explicit);
	let classical = edge(DependencyKind::Classical);
	let mapping = [(a, Some(a)), (b, Some(b))];
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let validate = |candidate: &[quest_compile::DependencyEdge]| {
		validate_mandatory_projection(&[explicit, classical], &mapping, candidate, &ledger)
	};
	validate(&[classical, explicit, classical])?;
	expect_true!(validate(&[classical, classical]).is_err());
	expect_true!(validate(&[explicit, edge(DependencyKind::Quantum)]).is_err());
	let reverse = quest_compile::DependencyEdge {
		before: b,
		after: a,
		..classical
	};
	expect_true!(matches!(
		validate(&[classical, explicit, reverse]),
		Err(quest_compile::Error::Cycle)
	));
	Ok(())
}

#[gtest]
fn mandatory_order_guard_rejects_deleted_endpoint_and_contraction_cycle() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let a = builder.gate(Gate::H, &[q], &[])?;
	let middle = builder.gate(Gate::Id, &[q], &[])?;
	let end = builder.gate(Gate::X, &[q], &[])?;
	builder.depend(a, middle)?;
	builder.depend(middle, end)?;
	let source = builder
		.finish()?
		.dependencies()
		.into_iter()
		.filter(|edge| edge.kind == DependencyKind::Explicit)
		.collect::<Vec<_>>();
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	expect_true!(
		validate_mandatory_projection(
			&source,
			&[(a, Some(a)), (middle, None), (end, Some(end))],
			&[],
			&ledger,
		)
		.is_err()
	);
	expect_true!(
		validate_mandatory_projection(
			&source,
			&[(a, Some(a)), (middle, Some(middle)), (end, Some(a))],
			&[
				quest_compile::DependencyEdge {
					before: a,
					after: middle,
					kind: DependencyKind::Explicit
				},
				quest_compile::DependencyEdge {
					before: middle,
					after: a,
					kind: DependencyKind::Explicit
				},
			],
			&ledger,
		)
		.is_err()
	);
	validate_mandatory_projection(
		&source,
		&[(a, Some(a)), (middle, Some(middle)), (end, Some(end))],
		&source,
		&ledger,
	)?;
	Ok(())
}

#[gtest]
fn mandatory_projection_enforces_tight_byte_budget_boundary() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let a = builder.gate(Gate::H, &[q], &[])?;
	let b = builder.gate(Gate::X, &[q], &[])?;
	let explicit = quest_compile::DependencyEdge {
		before: a,
		after: b,
		kind: DependencyKind::Explicit,
	};
	let classical = quest_compile::DependencyEdge {
		before: a,
		after: b,
		kind: DependencyKind::Classical,
	};
	let source = [explicit, classical];
	let mapping = [(a, Some(a)), (b, Some(b))];
	let candidate = [classical, explicit, classical];

	let probe = BudgetLedger::new(OptimizationLimits::default());
	validate_mandatory_projection(&source, &mapping, &candidate, &probe)?;
	let required_bytes = probe.usage().peak_bytes;
	// Tightened reservation covers mapped, retained, cycle_edges, nodes, DiGraph, and toposort buffers.
	let legacy_bytes = u64::try_from(
		source
			.len()
			.saturating_add(mapping.len())
			.saturating_add(candidate.len()),
	)?
	.saturating_mul(128);
	expect_gt!(required_bytes, legacy_bytes);

	let exact = BudgetLedger::new(OptimizationLimits::new(10_000_000, required_bytes)?);
	validate_mandatory_projection(&source, &mapping, &candidate, &exact)?;
	expect_eq!(exact.usage().peak_bytes, required_bytes);

	let short = BudgetLedger::new(OptimizationLimits::new(
		10_000_000,
		required_bytes.saturating_sub(1),
	)?);
	expect_true!(matches!(
		validate_mandatory_projection(&source, &mapping, &candidate, &short),
		Err(quest_compile::Error::StorageLimit)
	));
	Ok(())
}

#[gtest]
fn required_global_rejects_uncertified_numerical_composition() -> Result<()> {
	let matrix = Mat::from_fn(2, 2, |row, col| Complex64::new(f64::from(row == col), 0.0));
	let numerical = NumericalOperator::from_view(matrix.as_ref(), MatrixPolicy::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(numerical, &[builder.qubit(0)?], &[])?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::default(),
		ApproximationMode::global(ratio(1, 10))?,
	)?;
	expect_true!(Optimizer::from_region(builder.finish()?, &[], options).is_err());
	Ok(())
}

#[gtest]
fn bound_input_accounts_for_retained_numerical_payload_before_publication() -> Result<()> {
	let matrix = Mat::from_fn(16, 16, |row, col| {
		Complex64::new(f64::from(row == col.wrapping_add(1) % 16), 0.0)
	});
	let numerical = NumericalOperator::from_view(matrix.as_ref(), MatrixPolicy::default())?;
	let mut builder = QuantumRegionBuilder::new(4, 0)?;
	let targets = (0..4)
		.map(|index| builder.qubit(index))
		.collect::<quest_compile::Result<Vec<_>>>()?;
	builder.numerical(numerical, &targets, &[])?;
	let ideal = builder.finish()?;
	let deployment = DeploymentSnapshot::new(
		DeploymentKind::StateVector,
		4,
		false,
		false,
		false,
		0,
		1,
		16,
	)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::new(10_000_000, 1_024)?,
		ApproximationMode::Disabled,
	)?;
	expect_true!(Optimizer::from_region(ideal.clone(), &[], options.clone()).is_err());
	expect_true!(Optimizer::from_bound(ideal.bind(&[])?, options).is_err());
	Ok(())
}

#[gtest]
fn ideal_binding_reserves_symbolic_replay_work_before_bind() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(Angle::pi(1, 2)?), &[builder.qubit(0)?], &[])?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::new(10_000, 256 * 1024 * 1024)?,
		ApproximationMode::Disabled,
	)?;
	expect_true!(Optimizer::from_region(builder.finish()?, &[], options).is_err());
	Ok(())
}

#[gtest]
fn warmed_ideal_clones_keep_the_same_work_admission_limit() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(Angle::pi(1, 7)?), &[builder.qubit(0)?], &[])?;
	let ideal = builder.finish()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::new(10_000, 256 * 1024 * 1024)?,
		ApproximationMode::Disabled,
	)?;
	expect_true!(Optimizer::from_region(ideal.clone(), &[], options.clone()).is_err());
	ideal.clone().bind(&[])?.plan()?;
	expect_true!(Optimizer::from_region(ideal, &[], options).is_err());
	Ok(())
}

#[gtest]
fn ordinary_128_angle_ideal_program_fits_default_shared_work_limit() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let target = builder.qubit(0)?;
	let angle = Angle::pi(1, 2)?;
	for _ in 0..128 {
		builder.gate(Gate::Rz(angle.clone()), &[target], &[])?;
	}
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let result = Optimizer::from_region(builder.finish()?, &[], options)?.finish_without_search();
	expect_eq!(result.input_kind(), OptimizerInputKind::Region);
	expect_true!(result.budget().work < 10_000_000);
	Ok(())
}

#[gtest]
fn structured_input_accounts_for_retained_source_before_publication() -> Result<()> {
	let source = format!("qubit q; h q; {}", " ".repeat(4096));
	let structured = Program::<Constructed>::parse(&source, "large.qasm")?.verify()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::new(10_000_000, 1024)?,
		ApproximationMode::Disabled,
	)?;
	expect_true!(Optimizer::from_verified_structured(structured, options).is_err());
	Ok(())
}

#[gtest]
fn structured_input_rejects_target_width_mismatch() -> Result<()> {
	let structured = Program::<Constructed>::parse("qubit q; h q;", "width.qasm")?.verify()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, false, false, 0, 1, 4)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::NativeV2(NativeWeights::default()))?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	expect_true!(Optimizer::from_verified_structured(structured, options).is_err());
	Ok(())
}

#[gtest]
fn distributed_opaque_trace_uses_operation_content_not_fresh_occurrence_ids() -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let make_plan = |gate| -> quest_compile::Result<_> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.gate(gate, &[builder.qubit(0)?], &[])?;
		builder.finish()?.bind(&[])?.plan()
	};
	let first = make_plan(Gate::H)?;
	let same = make_plan(Gate::H)?;
	let changed = make_plan(Gate::X)?;
	let a = CommunicationCost::from_plan(&first, &ledger)?;
	let b = CommunicationCost::from_plan(&same, &ledger)?;
	let c = CommunicationCost::from_plan(&changed, &ledger)?;
	expect_eq!(&a, &b);
	expect_ne!(&a, &c);
	expect_true!(ledger.usage().retained_bytes > 0);
	drop((a, b, c));
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn plan_cost_derives_u_signed_flips_and_density_scalar_noop() -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let target = builder.qubit(0)?;
	let control = Control::new(builder.qubit(1)?, ControlState::Zero);
	builder.gate(Gate::Sx, &[target], &[])?;
	builder.gate(
		Gate::U {
			theta: Angle::radians(0.4)?,
			phi: Angle::radians(0.2)?,
			lambda: Angle::radians(0.3)?,
		},
		&[target],
		&[control],
	)?;
	let plan = builder.finish()?.bind(&[])?.plan()?;
	let state =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, false, false, 0, 1, 4)?;
	let target = OptimizationTarget::once(state, CostProfile::default())?;
	let cost = target
		.forecast(&plan, &ledger)?
		.native()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(cost.dispatches(), 12);
	expect_eq!(cost.state_passes(), 12);
	expect_eq!(cost.arithmetic(), 20);
	let density = DeploymentSnapshot::new(
		DeploymentKind::DensityMatrix,
		2,
		false,
		false,
		false,
		0,
		1,
		16,
	)?;
	let target = OptimizationTarget::once(density, CostProfile::default())?;
	let cost = target
		.forecast(&plan, &ledger)?
		.native()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(cost.dispatches(), 12);
	expect_eq!(cost.state_passes(), 11);
	expect_eq!(cost.arithmetic(), 19);
	Ok(())
}

#[gtest]
fn native_forecast_reserves_only_inventory_scratch_and_releases_it() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = b.qubit(0)?;
	let matrix = quest_compile::BoundGate::H.matrix(MatrixPolicy::default())?;
	b.numerical(matrix, &[q], &[])?;
	let plan = b.finish()?.bind(&[])?.plan()?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let target = OptimizationTarget::once(deployment, CostProfile::default())?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let score = target.forecast(&plan, &ledger)?;
	let usage = ledger.usage();
	expect_eq!(usage.retained_bytes, 0);
	expect_gt!(usage.peak_bytes, 0);
	expect_lt!(usage.peak_bytes, 8192);
	let exact = BudgetLedger::new(OptimizationLimits::new(usage.work, usage.peak_bytes)?);
	expect_eq!(target.forecast(&plan, &exact)?, score);
	let short = BudgetLedger::new(OptimizationLimits::new(
		usage.work,
		usage.peak_bytes.saturating_sub(1),
	)?);
	expect_true!(matches!(
		target.forecast(&plan, &short),
		Err(quest_compile::Error::StorageLimit)
	));
	expect_eq!(short.usage().retained_bytes, 0);
	expect_gt!(short.usage().work, 0);
	Ok(())
}
