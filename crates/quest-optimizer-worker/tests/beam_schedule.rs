#![cfg(all(feature = "zx", feature = "mitm", target_os = "linux"))]
use googletest::prelude::*;
use quest_compile::{
	ApproximationMode, BeamOptions, BeamWorkerFamily, CostProfile, DeploymentKind,
	DeploymentSnapshot, Error, Gate, OptimizationLimits, OptimizationOptions, OptimizationTarget,
	Optimizer, QuantumRegionBuilder, certified, optimizer,
};

fn clifford_options(width: usize) -> quest_compile::Result<OptimizationOptions> {
	let amplitudes = 1u64
		.checked_shl(u32::try_from(width).map_err(|_| Error::Budget("test width"))?)
		.ok_or(Error::Budget("test width"))?;
	let deployment = DeploymentSnapshot::new(
		DeploymentKind::StateVector,
		width,
		false,
		false,
		false,
		0,
		1,
		amplitudes,
	)?;
	OptimizationOptions::new(
		OptimizationTarget::once(deployment, CostProfile::CliffordTV2)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)
}

fn real_worker() -> Result<optimizer::Client> {
	Ok(optimizer::Client::new(
		env!("CARGO_BIN_EXE_quest-optimizer-worker"),
		optimizer::WorkerLimits::default(),
	)?)
}

#[gtest]
fn real_worker_rotates_zx_and_exact_mitm_across_windows_and_releases_leases() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], clifford_options(1)?)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 1, 32, 4)?,
		&real_worker()?,
		5,
		certified::Limits {
			bytes: 8 * 1024 * 1024,
			..certified::Limits::default()
		},
	)?;
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 4);
	let trace = report.worker_trace();
	expect_eq!(trace.len(), 4);
	expect_eq!(
		trace
			.iter()
			.map(|entry| (entry.family(), entry.seed(), entry.window()))
			.collect::<Vec<_>>(),
		vec![
			(BeamWorkerFamily::ZxOrdinary, 5, Some((0, 3))),
			(BeamWorkerFamily::ExactMitm, 6, Some((0, 3))),
			(BeamWorkerFamily::ZxOrdinary, 7, Some((4, 7))),
			(BeamWorkerFamily::ExactMitm, 8, Some((4, 7))),
		]
	);
	expect_false!(report.exact_regions().is_empty());
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn real_worker_cap_of_two_gives_zx_and_exact_mitm_one_turn_each() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], clifford_options(1)?)?;
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 1, 32, 2)?,
		&real_worker()?,
		12,
		certified::Limits::default(),
	)?;
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 2);
	let trace = report.worker_trace();
	expect_eq!(
		trace
			.iter()
			.map(|entry| (entry.family(), entry.seed(), entry.window()))
			.collect::<Vec<_>>(),
		vec![
			(BeamWorkerFamily::ZxOrdinary, 12, Some((0, 3))),
			(BeamWorkerFamily::ExactMitm, 13, Some((0, 3))),
		]
	);
	Ok(())
}
