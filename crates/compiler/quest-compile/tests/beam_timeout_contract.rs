#![cfg(all(feature = "workers", target_os = "linux"))]
use googletest::{Result, prelude::*};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::*;
use std::{os::unix::fs::PermissionsExt, time::Duration};

struct Script(std::path::PathBuf);
impl Drop for Script {
	fn drop(&mut self) {
		let _ = std::fs::remove_file(&self.0);
	}
}

#[gtest]
fn worker_timeout_discards_request_and_preserves_prior_exact_improvement() -> Result<()> {
	let path = std::env::temp_dir().join(format!("quest-beam-timeout-{}.sh", std::process::id()));
	std::fs::write(&path, "#!/bin/sh\ncat >/dev/null\nsleep 2\n")?;
	let script = Script(path);
	std::fs::set_permissions(&script.0, std::fs::Permissions::from_mode(0o700))?;
	let client = optimizer::Client::new(
		script.0.clone(),
		optimizer::WorkerLimits {
			wall_time: Duration::from_millis(100),
			..optimizer::WorkerLimits::default()
		},
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let bound = builder.finish()?.bind(&[])?;
	let options = TargetOptions::default_for(OptimizationTarget::once(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?,
		CostProfile::CliffordTV2,
	)?);
	let outcome = TargetOptimizer::from_bound(bound, options)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		certified::Limits::default(),
	)?;
	expect_eq!(outcome.stop_reason(), StopReason::Timeout);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	expect_true!(outcome.report().exact_regions().is_empty());
	expect_true!(outcome.instructions().is_empty());
	Ok(())
}

#[gtest]
fn worker_crash_stops_with_worker_failed_and_preserves_prior_exact_improvement() -> Result<()> {
	let path = std::env::temp_dir().join(format!("quest-beam-crash-{}.sh", std::process::id()));
	std::fs::write(&path, "#!/bin/sh\ncat >/dev/null\necho boom >&2\nexit 17\n")?;
	let script = Script(path);
	std::fs::set_permissions(&script.0, std::fs::Permissions::from_mode(0o700))?;
	let client = optimizer::Client::new(script.0.clone(), optimizer::WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let bound = builder.finish()?.bind(&[])?;
	let options = TargetOptions::default_for(OptimizationTarget::once(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?,
		CostProfile::CliffordTV2,
	)?);
	let outcome = TargetOptimizer::from_bound(bound, options)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		certified::Limits::default(),
	)?;
	expect_eq!(outcome.stop_reason(), StopReason::WorkerFailed);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	expect_true!(outcome.instructions().is_empty());
	Ok(())
}
