//! Real plans exercise the same profile and deployment checks as candidate selection.
use faer::Mat;
use googletest::{Result, prelude::*};
use num_complex::Complex64;
use quest_compile::{
	Angle, BudgetLedger, Control, ControlState, CostComparison, CostProfile, DeploymentKind,
	DeploymentSnapshot, Error, Gate, MatrixPolicy, NativeOverhead, NativeWeights,
	NumericalOperator, OptimizationLimits, OptimizationTarget, QuantumRegionBuilder, RBig,
	RegionPlan, SimulatorProfile, TerminalOptions, prelude::*,
};
use std::num::NonZeroU32;

fn ratio(n: i64, d: i64) -> RBig {
	RBig::from_parts_signed(n.into(), d.into())
}

fn ledger() -> BudgetLedger {
	BudgetLedger::new(OptimizationLimits::default())
}

fn distributed() -> quest_compile::Result<DeploymentSnapshot> {
	DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, true, false, 0, 2, 4)
}

fn matrix() -> quest_compile::Result<NumericalOperator> {
	let entries = Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.0));
	Ok(NumericalOperator::from_view(
		entries.as_ref(),
		MatrixPolicy::default(),
	)?)
}

fn matrix_plan(width: usize) -> quest_compile::Result<RegionPlan> {
	let mut builder = QuantumRegionBuilder::new(width, 0)?;
	builder.numerical(matrix()?, &[builder.qubit(0)?], &[])?;
	builder.finish()?.bind(&[])?.plan()
}

const OVERHEAD: NativeOverhead = NativeOverhead {
	coordination_steps: 5,
	communication_bytes: 8,
};

#[gtest]
fn preparation_is_charged_once_and_only_passes_and_arithmetic_scale_with_density() -> Result<()> {
	let density = DeploymentSnapshot::new(
		DeploymentKind::DensityMatrix,
		2,
		false,
		true,
		false,
		0,
		2,
		8,
	)?;
	for (deployment, per_run, total) in [
		(distributed()?, ratio(81, 8), ratio(163, 8)),
		(density, ratio(241, 16), ratio(121, 4)),
	] {
		let target = OptimizationTarget::new(deployment, ratio(2, 1), CostProfile::default())?;
		let plan = matrix_plan(deployment.width())?;
		let forecast = target.forecast(&plan, &ledger())?.with_overhead(OVERHEAD)?;
		let score = target.native_score(&forecast)?;
		expect_eq!(score.preparation(), &ratio(1, 8));
		expect_eq!(score.known_per_execution(), &per_run);
		expect_eq!(score.known_total(), &total);
		expect_true!(score.opaque().is_some());
	}
	Ok(())
}

#[gtest]
fn custom_integer_weights_and_fractional_executions_are_exact() -> Result<()> {
	let [
		preparation_kib,
		dispatch,
		state_pass,
		arithmetic,
		coordination,
		communication,
	] = [2, 3, 4, 5, 6, 7].map(|n| NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN));
	let weights = NativeWeights {
		preparation_kib,
		dispatch,
		state_pass,
		arithmetic,
		coordination,
		communication,
	};
	let target =
		OptimizationTarget::new(distributed()?, ratio(3, 2), CostProfile::NativeV2(weights))?;
	let forecast = target
		.forecast(&matrix_plan(3)?, &ledger())?
		.with_overhead(OVERHEAD)?;
	let score = target.native_score(&forecast)?;
	expect_eq!(target.expected_executions(), &ratio(3, 2));
	expect_eq!(score.preparation(), &ratio(1, 4));
	expect_eq!(score.known_per_execution(), &ratio(383, 8));
	expect_eq!(score.known_total(), &ratio(1153, 16));
	Ok(())
}

#[gtest]
fn forecasts_require_matching_profile_weights_and_deployment() -> Result<()> {
	let local =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, false, false, 0, 1, 8)?;
	let plan = matrix_plan(3)?;
	let ledger = ledger();
	let target = OptimizationTarget::once(local, CostProfile::default())?;
	let original = target.forecast(&plan, &ledger)?;
	expect_true!(original.clifford().is_none());
	expect_true!(original.clone().with_overhead(OVERHEAD).is_err());
	let other_weights = NativeWeights {
		state_pass: NonZeroU32::MIN,
		..NativeWeights::default()
	};
	for other in [
		OptimizationTarget::once(local, CostProfile::CliffordTV2)?,
		OptimizationTarget::once(local, CostProfile::NativeV2(other_weights))?,
		OptimizationTarget::once(distributed()?, CostProfile::default())?,
	] {
		let foreign = other.forecast(&plan, &ledger)?;
		expect_true!(target.compare(&original, &foreign).is_err());
		expect_true!(target.native_score(&foreign).is_err());
		if other.profile() == CostProfile::CliffordTV2 {
			expect_true!(foreign.native().is_none());
			expect_true!(other.native_score(&foreign).is_err());
		}
	}
	Ok(())
}

#[gtest]
fn equal_distributed_traces_cancel_but_changed_traces_block_both_profiles() -> Result<()> {
	let make = |gate| -> quest_compile::Result<_> {
		let mut b = QuantumRegionBuilder::new(3, 0)?;
		b.gate(gate, &[b.qubit(0)?], &[])?;
		b.finish()?.bind(&[])?.plan()
	};
	for profile in [CostProfile::default(), CostProfile::CliffordTV2] {
		let target = OptimizationTarget::once(distributed()?, profile)?;
		let ledger = ledger();
		let old = target.forecast(&make(Gate::T)?, &ledger)?;
		let same = target.forecast(&make(Gate::T)?, &ledger)?;
		let changed = target.forecast(&make(Gate::Id)?, &ledger)?;
		expect_eq!(target.compare(&same, &old)?, CostComparison::Equal);
		expect_eq!(target.compare(&changed, &old)?, CostComparison::Unscorable);
		if profile == CostProfile::default() {
			let baseline = old.with_overhead(OVERHEAD)?;
			expect_eq!(target.compare(&same, &baseline)?, CostComparison::Better);
			expect_eq!(
				target.compare(&changed, &baseline)?,
				CostComparison::Unscorable
			);
		}
	}
	Ok(())
}

#[gtest]
fn controlled_dense_arithmetic_and_trace_follow_native_dispatch_mode() -> Result<()> {
	let matrix = matrix()?;
	let admitted = matrix
		.clone()
		.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	let plan = |operator| -> quest_compile::Result<_> {
		let mut b = QuantumRegionBuilder::new(4, 0)?;
		let controls = (1..4)
			.map(|i| Ok(Control::new(b.qubit(i)?, ControlState::Zero)))
			.collect::<quest_compile::Result<Vec<_>>>()?;
		b.numerical(operator, &[b.qubit(0)?], &controls)?;
		b.finish()?.bind(&[])?.plan()
	};
	let deployment = DeploymentSnapshot::new(
		DeploymentKind::DensityMatrix,
		4,
		false,
		true,
		false,
		0,
		2,
		128,
	)?;
	let target = OptimizationTarget::once(deployment, CostProfile::default())?;
	let general = target.forecast(&plan(matrix)?, &ledger())?;
	let specialized = target.forecast(&plan(admitted)?, &ledger())?;
	let a = general.native().ok_or(Error::InvalidId)?;
	let b = specialized.native().ok_or(Error::InvalidId)?;
	expect_eq!(
		(a.arithmetic(), a.payload_bytes(), a.dispatches()),
		(16, 8192, 2)
	);
	expect_eq!(
		(b.arithmetic(), b.payload_bytes(), b.dispatches()),
		(2, 128, 1)
	);
	expect_eq!(
		target.compare(&specialized, &general)?,
		CostComparison::Unscorable
	);
	Ok(())
}

#[gtest]
fn logical_operations_and_native_dispatches_have_different_units() -> Result<()> {
	let gate = Gate::U {
		theta: Angle::radians(0.4)?,
		phi: Angle::radians(0.2)?,
		lambda: Angle::radians(0.3)?,
	};
	let target = OptimizationTarget::once(distributed()?, CostProfile::default())?;
	for (gate, negative, calls) in [
		(Gate::Id, false, 0),
		(gate.clone(), false, 4),
		(gate, true, 10),
	] {
		let mut b = QuantumRegionBuilder::new(3, 0)?;
		let controls = [Control::new(b.qubit(1)?, ControlState::Zero)];
		b.gate(gate, &[b.qubit(0)?], if negative { &controls } else { &[] })?;
		let region = b.finish()?.bind(&[])?;
		expect_eq!(
			region
				.logical_estimate(SimulatorProfile::StateVector)?
				.logical_operations,
			1
		);
		let forecast = target.forecast(&region.plan()?, &ledger())?;
		expect_eq!(
			forecast.native().ok_or(Error::InvalidId)?.dispatches(),
			calls
		);
	}
	Ok(())
}

#[gtest]
fn terminal_publishes_only_when_the_weighted_improvement_is_strict() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	let region = b.finish()?.bind(&[])?;
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	// H and X cost ten. The fused matrix costs five plus 1/8 KiB of payload.
	for (weight, length) in [(39, 1), (40, 2), (41, 2)] {
		let weights = NativeWeights {
			preparation_kib: NonZeroU32::new(weight).ok_or(Error::InvalidId)?,
			..NativeWeights::default()
		};
		let target = OptimizationTarget::once(deployment, CostProfile::NativeV2(weights))?;
		let result =
			region
				.clone()
				.schedule_and_fuse(TerminalOptions::default(), &target, &ledger())?;
		expect_eq!(result.program().instructions().len(), length);
	}
	// With default weights the crossover is exactly 1/40. All three
	// expectations round to the same binary64 value.
	for (numerator, length) in [
		(99_999_999_999_999_999, 2),
		(100_000_000_000_000_000, 2),
		(100_000_000_000_000_001, 1),
	] {
		let target = OptimizationTarget::new(
			deployment,
			ratio(numerator, 4_000_000_000_000_000_000),
			CostProfile::default(),
		)?;
		let result =
			region
				.clone()
				.schedule_and_fuse(TerminalOptions::default(), &target, &ledger())?;
		expect_eq!(result.program().instructions().len(), length);
	}
	Ok(())
}

#[gtest]
fn deployment_checks_the_signed_index_range_and_physical_rank_limit() -> Result<()> {
	let density = |nodes, local| {
		DeploymentSnapshot::new(
			DeploymentKind::DensityMatrix,
			2,
			false,
			true,
			false,
			0,
			nodes,
			local,
		)
	};
	expect_eq!(density(4, 4)?.nodes(), 4);
	expect_true!(density(8, 2).is_err());
	expect_true!(
		DeploymentSnapshot::new(
			DeploymentKind::StateVector,
			63,
			false,
			false,
			false,
			0,
			1,
			1u64 << 63,
		)
		.is_err()
	);
	Ok(())
}

#[gtest]
fn small_matrix_forecast_reserves_cache_storage_before_insertion() -> Result<()> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let target = OptimizationTarget::once(deployment, CostProfile::default())?;
	let ledger = BudgetLedger::new(OptimizationLimits::new(4096, 256)?);
	expect_true!(matches!(
		target.forecast(&matrix_plan(1)?, &ledger),
		Err(Error::Budget("dispatch recipe storage"))
	));
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn two_signed_controls_make_pairwise_rotation_fusion_too_expensive() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(3, 0)?;
	let controls = [
		Control::new(b.qubit(1)?, ControlState::Zero),
		Control::new(b.qubit(2)?, ControlState::One),
	];
	let q = b.qubit(0)?;
	b.gate(Gate::Ry(Angle::radians(0.23)?), &[q], &controls)?;
	b.gate(Gate::Rz(Angle::radians(-0.41)?), &[q], &controls)?;
	b.gate(Gate::Rx(Angle::radians(0.17)?), &[q], &controls)?;
	let local =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 3, false, false, false, 0, 1, 8)?;
	let target = OptimizationTarget::once(local, CostProfile::default())?;
	let result =
		b.finish()?
			.bind(&[])?
			.schedule_and_fuse(TerminalOptions::default(), &target, &ledger())?;
	let report = result.report();
	expect_eq!(report.status(), quest_compile::TerminalStatus::Complete);
	expect_eq!(report.fusions(), 0);
	let score = target.native_score(report.published_cost().ok_or(Error::InvalidId)?)?;
	expect_eq!(score.known_total(), &ratio(14, 1));
	Ok(())
}
