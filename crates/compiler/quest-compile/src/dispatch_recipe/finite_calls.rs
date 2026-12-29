//! Native forecasts over actual checked calls, before the finite enum switch.
use super::{PreparedRecipeInventory as Inventory, RecipeLimits};
use crate::{Gate, QuantumRegionBuilder};
use googletest::{Result, prelude::*};
use quest_language::{Routine, Unitary, routine::inspect, semantic::CompileLimits};

#[gtest]
fn repeats_change_dispatches_without_expanding_inventory() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let handle = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let caller = QuantumRegionBuilder::new(1, 0)?;
	let wires = [caller.qubit(0)?];
	let region = caller.finish()?;
	let inventory = |count| -> Result<Inventory> {
		let call = inspect::bind(&region, handle.repeat(count)?, &wires, &[], &[], &[])?;
		Ok(Inventory::from_operations(
			1,
			[&call].into_iter(),
			false,
			RecipeLimits::default(),
			None,
		)?)
	};
	let once = inventory(1)?;
	let many = inventory(1_000_000)?;
	expect_eq!(inventory(0)?.native_dispatches(), 0);
	expect_eq!(once.native_dispatches(), 1);
	expect_eq!(many.native_dispatches(), 1_000_000);
	expect_eq!(many.work(), once.work());
	expect_eq!(many.retained_bytes(), once.retained_bytes());
	Ok(())
}

use crate::{
	Angle, BudgetLedger, CommunicationCost, Control, ControlState, CostComparison, CostProfile,
	DeploymentKind, DeploymentSnapshot, OptimizationLimits, OptimizationTarget,
};

fn ledger() -> BudgetLedger {
	BudgetLedger::new(OptimizationLimits::default())
}

fn distributed() -> crate::Result<OptimizationTarget> {
	OptimizationTarget::once(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, true, false, 0, 2, 2)?,
		CostProfile::default(),
	)
}

#[gtest]
fn independent_entries_share_trace_only_for_identical_ordered_contents() -> Result<()> {
	let body = |padding| -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		if padding {
			builder.gate(Gate::Id, &[q], &[])?;
			builder.barrier(&[q])?;
		}
		let x = Angle::parameter(builder.parameter("x")?)?;
		builder.gate(Gate::Rx(x), &[q], &[])?;
		Ok(Routine::<Unitary>::from_region(
			&builder.finish()?,
			CompileLimits::default(),
		)?)
	};
	let caller = QuantumRegionBuilder::new(2, 0)?;
	let wires = [caller.qubit(1)?];
	let c = caller.qubit(0)?;
	let region = caller.finish()?;
	let target = distributed()?;
	let simple = body(false)?;
	let padded = body(true)?;
	expect_false!(simple.same_entry(&padded));
	let forecast = |handle, state, value| -> Result<_> {
		let call = inspect::bind(
			&region,
			handle,
			&wires,
			&[Control::new(c, state)],
			&[Angle::radians(value)?],
			&[],
		)?;
		Ok(target.forecast_operations(2, std::iter::once(&call), &ledger())?)
	};
	let baseline = forecast(simple.clone(), ControlState::Zero, 0.25)?;
	let same = forecast(padded, ControlState::Zero, 0.25)?;
	expect_eq!(target.compare(&same, &baseline)?, CostComparison::Equal);
	for distinct in [
		forecast(simple.clone(), ControlState::One, 0.25)?,
		forecast(simple.clone(), ControlState::Zero, -0.25)?,
		forecast(simple.adjoint(), ControlState::Zero, 0.25)?,
		forecast(simple.repeat(2)?, ControlState::Zero, 0.25)?,
	] {
		expect_eq!(
			target.compare(&distinct, &baseline)?,
			CostComparison::Unscorable
		);
	}
	Ok(())
}

#[gtest]
fn trace_bounds_both_passes_and_keeps_work_spent_after_failure() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let mut child = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let caller = QuantumRegionBuilder::new(1, 0)?;
	let wires = [caller.qubit(0)?];
	let region = caller.finish()?;
	let call = inspect::bind(&region, child.repeat(3)?, &wires, &[], &[], &[])?;
	let trace =
		|budget: &BudgetLedger| CommunicationCost::from_operations([&call].into_iter(), budget);
	let budget = ledger();
	drop(trace(&budget)?);
	let usage = budget.usage();
	expect_eq!(usage.retained_bytes, 0);
	let exact = BudgetLedger::new(OptimizationLimits::new(usage.work, usage.peak_bytes)?);
	drop(trace(&exact)?);
	for (work, bytes) in [
		(usage.work.saturating_sub(1), usage.peak_bytes),
		(usage.work, usage.peak_bytes.saturating_sub(1)),
	] {
		let short = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		expect_true!(trace(&short).is_err());
		expect_eq!(short.usage().retained_bytes, 0);
		expect_gt!(short.usage().work, 0);
	}
	for _ in 0..18 {
		child = child.conjugated_by(&child, CompileLimits::default())?;
	}
	let shared = inspect::bind(&region, child, &wires, &[], &[], &[])?;
	let tiny = BudgetLedger::new(OptimizationLimits::new(32, 1024)?);
	expect_true!(CommunicationCost::from_operations([&shared].into_iter(), &tiny).is_err());
	expect_eq!(tiny.usage().work, 32);
	Ok(())
}

use crate::{BoundGate, MatrixPolicy};
use quest_language::{Numerical, routine::BoundInvocation};

#[gtest]
fn overlapping_publications_share_definitions_and_only_the_same_padded_matrix() -> Result<()> {
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let matrix = BoundGate::X.matrix(policy)?;
	let handle = |payload| -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.numerical(payload, &[builder.qubit(0)?], &[])?;
		Ok(Routine::<Numerical>::from_region(
			&builder.finish()?,
			0.,
			policy,
			limits,
		)?)
	};
	let caller = QuantumRegionBuilder::new(1, 0)?;
	let wires = [caller.qubit(0)?];
	let region = caller.finish()?;
	let call = |body| inspect::bind(&region, body, &wires, &[], &[], &[]);
	let root = handle(matrix.clone())?;
	let first = call(root.clone())?;
	let same = call(root.adjoint())?;
	let shared = call(handle(matrix)?)?;
	let independent = call(handle(BoundGate::X.matrix(policy)?)?)?;
	let admit = |budget: &BudgetLedger, site: &BoundInvocation| {
		// One verified publication, finite history and padded operator, with
		// a fresh walk including its temporary publication-local matrix set.
		budget.admit_program(16 * 1024, 64, size_of::<BoundInvocation>(), |walk| {
			Ok(inspect::retain(site.symbolic(), walk, limits)?.0)
		})
	};
	let pair = |other: &BoundInvocation| -> Result<_> {
		let budget = ledger();
		let a = admit(&budget, &first)?;
		let one = budget.usage().retained_bytes;
		let b = admit(&budget, other)?;
		let both = budget.usage();
		drop(a);
		expect_eq!(budget.usage().retained_bytes, one);
		drop(b);
		expect_eq!(budget.usage().retained_bytes, 0);
		expect_eq!(budget.usage().work, both.work);
		Ok(both)
	};
	let two = pair(&same)?;
	let one_matrix = pair(&shared)?;
	let distinct = pair(&independent)?;
	expect_lt!(two.retained_bytes, one_matrix.retained_bytes);
	expect_lt!(one_matrix.retained_bytes, distinct.retained_bytes);
	for (work, bytes, fits) in [
		(two.work, two.peak_bytes, true),
		(two.work.saturating_sub(1), two.peak_bytes, false),
		(two.work, two.peak_bytes.saturating_sub(1), false),
	] {
		let budget = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		let winner = admit(&budget, &first)?;
		let live = budget.usage().retained_bytes;
		expect_eq!(admit(&budget, &same).is_ok(), fits);
		expect_eq!(budget.usage().retained_bytes, live);
		drop(winner);
		expect_eq!(budget.usage().retained_bytes, 0);
	}
	Ok(())
}
use crate::BoundAngleTarget;

#[gtest]
fn rebind_keeps_formals_and_compares_actual_bits_targets_and_capability() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(builder.parameter("theta")?)?;
	builder.gate(
		Gate::Rz(theta.added(&Angle::pi(1, 2)?)?),
		&[builder.qubit(0)?],
		&[],
	)?;
	let body = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let mut caller = QuantumRegionBuilder::new(2, 0)?;
	let parameter = caller.parameter("p")?;
	let actual = Angle::parameter(parameter)?.negated()?;
	let wires = [caller.qubit(1)?];
	let controls = [Control::new(caller.qubit(0)?, ControlState::Zero)];
	let region = caller.finish()?;
	let angles = [actual.clone()];
	let site = inspect::bind(
		&region,
		body.clone(),
		&wires,
		&controls,
		&angles,
		&[(parameter, 0.0)],
	)?;
	let source = site.symbolic().clone();
	expect_eq!(source.angles(), &[actual]);
	expect_eq!(source.targets(), &wires);
	expect_eq!(source.controls(), &controls);
	let rebind = |value| inspect::rebind(&region, &source, &[(parameter, value)]);
	expect_eq!(site, rebind(0.0)?);
	expect_true!(rebind(f64::NAN).is_err());
	let next = rebind(-0.0)?;
	expect_ne!(site, next);
	expect_eq!(site.symbolic(), next.symbolic());
	for (call, bits) in [(&site, (-0.0_f64).to_bits()), (&next, 0.0_f64.to_bits())] {
		let (value, target) = call.arguments().next().ok_or(crate::Error::InvalidId)?;
		expect_eq!(value.to_bits(), bits);
		expect_eq!(target, &BoundAngleTarget::DyadicRadians { bits });
	}
	let weaker: Routine<Numerical> = body.clone().into();
	let weakened = inspect::bind(
		&region,
		weaker,
		&wires,
		&controls,
		&angles,
		&[(parameter, 0.)],
	)?;
	expect_eq!(source.identity(), weakened.symbolic().identity());
	expect_ne!(site, weakened);
	for changed in [body.adjoint(), body.repeat(2)?] {
		expect_ne!(
			site,
			inspect::bind(
				&region,
				changed,
				&wires,
				&controls,
				&angles,
				&[(parameter, 0.)]
			)?
		);
	}
	let mut other = QuantumRegionBuilder::new(2, 0)?;
	let foreign = other.parameter("p")?;
	expect_true!(inspect::rebind(&other.finish()?, &source, &[(foreign, 0.)]).is_err());
	let affine = Angle::parameter(parameter)?.added(&Angle::pi(1, 3)?)?;
	let exact = inspect::bind(
		&region,
		body,
		&wires,
		&controls,
		&[affine],
		&[(parameter, 1.25)],
	)?;
	expect_true!(matches!(
		exact.arguments().next(),
		Some((_, BoundAngleTarget::AffinePi { .. }))
	));
	expect_eq!(
		exact,
		inspect::rebind(&region, exact.symbolic(), &[(parameter, 1.25)])?
	);
	Ok(())
}

#[gtest]
fn same_trace_never_proves_same_invocation() -> Result<()> {
	let caller = QuantumRegionBuilder::new(2, 0)?;
	let wires = [caller.qubit(0)?];
	let region = caller.finish()?;
	let body = || -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let p = Angle::parameter(builder.parameter("theta")?)?;
		builder.gate(Gate::Rx(p), &[builder.qubit(0)?], &[])?;
		Ok(Routine::<Unitary>::from_region(
			&builder.finish()?,
			CompileLimits::default(),
		)?)
	};
	let bind = |handle, angle| inspect::bind(&region, handle, &wires, &[], &[angle], &[]);
	let root = body()?;
	let zero = bind(root.clone(), Angle::radians(0.)?)?;
	let minus = bind(root.clone(), Angle::radians(-0.)?)?;
	expect_ne!(zero.symbolic(), minus.symbolic());
	expect_ne!(zero, minus);
	let forecast =
		|site: &BoundInvocation| CommunicationCost::from_operations([site].into_iter(), &ledger());
	for equal_cost in [
		bind(body()?, Angle::radians(0.)?)?,
		bind(root, Angle::pi(0, 1)?)?,
	] {
		expect_eq!(forecast(&zero)?, forecast(&equal_cost)?);
		expect_ne!(zero, equal_cost);
	}
	Ok(())
}

mod profiles;

#[gtest]
fn nested_frame_distinguishes_a_child_from_the_same_parent_gate() -> Result<()> {
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let gate = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let empty =
		Routine::<Unitary>::from_region(&QuantumRegionBuilder::new(1, 0)?.finish()?, limits)?;
	let wrapped = gate.conjugated_by(&empty, limits)?;
	let caller = QuantumRegionBuilder::new(1, 0)?;
	let wires = [caller.qubit(0)?];
	let region = caller.finish()?;
	let trace = |body| -> Result<_> {
		let call = inspect::bind(&region, body, &wires, &[], &[], &[])?;
		Ok(CommunicationCost::from_operations(
			std::iter::once(&call),
			&ledger(),
		)?)
	};
	expect_ne!(trace(gate)?, trace(wrapped)?);
	Ok(())
}

mod storage;
