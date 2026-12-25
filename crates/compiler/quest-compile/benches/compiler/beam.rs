//! Local and bounded worker beam searches. Verify outputs, traces and leases outside timing.
use super::{bench_stage, reference};
use criterion::Criterion;
use quest_compile::{
	ApproximationMode, BeamOptions, CostProfile, DeploymentKind, DeploymentSnapshot, Gate,
	OptimizationLimits, OptimizationOptions, OptimizationTarget, Optimizer, OptimizerInput,
	PassClaim, QuantumRegion, QuantumRegionBuilder, RegionPlan,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn bound_plan(input: OptimizerInput) -> Result<RegionPlan> {
	match input {
		OptimizerInput::Region { bound, .. } | OptimizerInput::Bound(bound) => Ok(bound.plan()?),
		OptimizerInput::VerifiedStructured(_) => Err("expected bound region output".into()),
	}
}

/// Seven-instruction Clifford circuit with two barrier-separated windows:
/// `H; X; H` (equals `Z`) and `H; Z; H` (equals `X`).
fn windowed_clifford() -> Result<QuantumRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	Ok(builder.finish()?)
}

/// Local exact-algebra fixture (`H; H; S; Sdg; H; X; H; barrier; H; Z; H`).
fn local_cancel_clifford() -> Result<QuantumRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::S, &[q], &[])?;
	builder.gate(Gate::Sdg, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	Ok(builder.finish()?)
}

/// `H` followed by `X`, matching `compiler/terminal_accepted_pair` under Native V2.
fn native_pair() -> Result<QuantumRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	Ok(builder.finish()?)
}

fn options_for(profile: CostProfile) -> Result<OptimizationOptions> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	Ok(OptimizationOptions::new(
		OptimizationTarget::once(deployment, profile)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?)
}

fn verify_local(
	name: &str,
	region: &QuantumRegion,
	config: &OptimizationOptions,
	beam: BeamOptions,
	expected_claim: PassClaim,
) -> Result<()> {
	let input_plan = region.clone().bind(&[])?.plan()?;
	let optimizer = Optimizer::from_region(region.clone(), &[], config.clone())?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search(beam)?;
	let report = outcome
		.search_report()
		.ok_or("missing BeamReport on local search")?;
	if outcome.claim().kind() != expected_claim || outcome.claim().output() != outcome.snapshot_id()
	{
		return Err(format!(
			"{name} unexpected claim {:?} (expected {expected_claim:?})",
			outcome.claim().kind()
		)
		.into());
	}
	#[cfg(feature = "workers")]
	if report.worker_requests() != 0 || !report.worker_trace().is_empty() {
		return Err(format!(
			"{name} unexpectedly recorded {} worker requests",
			report.worker_requests()
		)
		.into());
	}
	let budget = outcome.budget();
	let steps = report.selected_steps().len();
	let rounds = report.rounds();
	let generated = report.generated();
	let admitted = report.admitted();
	let claim_kind = outcome.claim().kind();
	let output_plan = bound_plan(outcome.into_input())?;
	let (error, column) = reference::worst_column(&input_plan, &output_plan)?;
	if error > 1e-12 {
		return Err(format!("{name} column {column} error {error}").into());
	}
	eprintln!(
		"{name} claim={claim_kind:?} steps={steps} rounds={rounds} generated={generated} admitted={admitted} worker_requests=0 out_ops={} max_error={error:e} work={} peak_bytes={} retained_bytes={}",
		output_plan.instructions().len(),
		budget.work,
		budget.peak_bytes,
		budget.retained_bytes,
	);
	drop(output_plan);
	if ledger.usage().retained_bytes != 0 {
		return Err(format!(
			"{name} leaked {} retained bytes",
			ledger.usage().retained_bytes
		)
		.into());
	}
	Ok(())
}

fn local_benchmarks(criterion: &mut Criterion) -> Result<()> {
	let beam_windows = BeamOptions::new(1, 1, 32, 4)?;
	let clifford = options_for(CostProfile::CliffordTV2)?;
	let native = options_for(CostProfile::default())?;
	let cases = [
		(
			"compiler/beam_local_windows_7",
			windowed_clifford()?,
			&clifford,
			beam_windows,
			PassClaim::Unchanged,
		),
		(
			"compiler/beam_local_cancel_11",
			local_cancel_clifford()?,
			&clifford,
			beam_windows,
			PassClaim::ExactAlgebra,
		),
		(
			"compiler/beam_local_native_pair",
			native_pair()?,
			&native,
			BeamOptions::default(),
			PassClaim::NumericalRounding,
		),
	];
	for (name, region, config, beam, expected_claim) in cases {
		verify_local(name, &region, config, beam, expected_claim)?;
		bench_stage(criterion, name, &region, |input| -> Result<_> {
			Ok(Optimizer::from_region(input, &[], config.clone())?.search(beam)?)
		})?;
	}
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
mod worker_cases {
	use super::{Result, bound_plan, options_for, reference, windowed_clifford};
	use crate::bench_stage;
	use criterion::Criterion;
	use quest_compile::{
		BeamOptions, BeamWorkerDisposition, BeamWorkerFamily, CostProfile, Optimizer, PassClaim,
		QuantumRegion, certified, optimizer,
	};
	use std::path::PathBuf;

	fn resolve_worker_bin() -> Result<PathBuf> {
		if let Some(explicit) = std::env::var_os("QUEST_OPTIMIZER_WORKER_BIN") {
			let path = PathBuf::from(explicit);
			if path.is_file() {
				return Ok(path);
			}
			return Err(format!(
				"QUEST_OPTIMIZER_WORKER_BIN does not exist: {}",
				path.display()
			)
			.into());
		}
		let current = std::env::current_exe()?;
		if let Some(release_dir) = current.parent().and_then(std::path::Path::parent) {
			let candidate = release_dir.join("quest-optimizer-worker");
			if candidate.is_file() {
				return Ok(candidate);
			}
		}
		Err("quest-optimizer-worker binary not found; set QUEST_OPTIMIZER_WORKER_BIN".into())
	}

	type TraceItem = (
		BeamWorkerFamily,
		u64,
		Option<(usize, usize)>,
		BeamWorkerDisposition,
	);

	fn expected_trace(cap: usize, seed: u64) -> Result<Vec<TraceItem>> {
		let full = [
			(
				BeamWorkerFamily::ZxOrdinary,
				seed,
				Some((0, 3)),
				BeamWorkerDisposition::AdmittedImproved,
			),
			(
				BeamWorkerFamily::ExactMitm,
				seed.checked_add(1).ok_or("seed overflow")?,
				Some((0, 3)),
				BeamWorkerDisposition::AdmittedNotImproved,
			),
			(
				BeamWorkerFamily::ZxOrdinary,
				seed.checked_add(2).ok_or("seed overflow")?,
				Some((4, 7)),
				BeamWorkerDisposition::AdmittedNotImproved,
			),
			(
				BeamWorkerFamily::ExactMitm,
				seed.checked_add(3).ok_or("seed overflow")?,
				Some((4, 7)),
				BeamWorkerDisposition::AdmittedNotImproved,
			),
		];
		Ok(full.into_iter().take(cap).collect())
	}

	fn verify_worker_case(
		name: &str,
		region: &QuantumRegion,
		cap: usize,
		seed: u64,
		client: &optimizer::Client,
		limits: certified::Limits,
	) -> Result<()> {
		let config = options_for(CostProfile::CliffordTV2)?;
		let input_plan = region.clone().bind(&[])?.plan()?;
		let optimizer = Optimizer::from_region(region.clone(), &[], config)?;
		let ledger = optimizer.ledger().clone();
		let beam = BeamOptions::new(1, 1, 32, cap)?;
		let outcome = optimizer.search_with_workers(beam, client, seed, limits)?;
		let report = outcome
			.search_report()
			.ok_or("missing BeamReport on worker search")?;
		let actual_trace: Vec<_> = report
			.worker_trace()
			.iter()
			.map(|entry| {
				(
					entry.family(),
					entry.seed(),
					entry.window(),
					entry.disposition().clone(),
				)
			})
			.collect();
		let expected = expected_trace(cap, seed)?;
		if report.worker_requests() != cap || actual_trace != expected {
			return Err(format!(
				"{name} unexpected worker trace: requests={} trace={actual_trace:?} expected={expected:?}",
				report.worker_requests()
			)
			.into());
		}
		if outcome.claim().kind() != PassClaim::ExactReplayed
			|| report.exact_regions().len() != 1
			|| outcome.claim().output() != outcome.snapshot_id()
		{
			return Err(format!(
				"{name} unexpected claim {:?} or exact certificate count {}",
				outcome.claim().kind(),
				report.exact_regions().len()
			)
			.into());
		}
		let budget = outcome.budget();
		let claim_kind = outcome.claim().kind();
		let stop_reason = outcome.stop_reason();
		let steps = report.selected_steps().len();
		let worker_requests = report.worker_requests();
		let exact_certs = report.exact_regions().len();
		let output_plan = bound_plan(outcome.into_input())?;
		if output_plan.instructions().len() != 5 {
			return Err(format!(
				"{name} expected 5 instructions, got {}",
				output_plan.instructions().len()
			)
			.into());
		}
		let (error, column) = reference::worst_column(&input_plan, &output_plan)?;
		if error > 1e-12 {
			return Err(format!("{name} column {column} error {error}").into());
		}
		eprintln!(
			"{name} claim={claim_kind:?} stop={stop_reason:?} steps={steps} worker_requests={worker_requests} exact_certs={exact_certs} out_ops={} max_error={error:e} work={} peak_bytes={} retained_bytes={} trace={actual_trace:?}",
			output_plan.instructions().len(),
			budget.work,
			budget.peak_bytes,
			budget.retained_bytes,
		);
		drop(output_plan);
		if ledger.usage().retained_bytes != 0 {
			return Err(format!(
				"{name} leaked {} retained bytes",
				ledger.usage().retained_bytes
			)
			.into());
		}
		Ok(())
	}

	pub(super) fn benchmarks(criterion: &mut Criterion) -> Result<()> {
		let worker_bin = resolve_worker_bin()?;
		let client = optimizer::Client::new(&worker_bin, optimizer::WorkerLimits::default())?;
		let limits = certified::Limits {
			bytes: 8 * 1024 * 1024,
			..certified::Limits::default()
		};
		let region = windowed_clifford()?;
		let config = options_for(CostProfile::CliffordTV2)?;
		for (name, cap, seed) in [
			("compiler/beam_worker_cap_1", 1usize, 5u64),
			("compiler/beam_worker_cap_2", 2usize, 5u64),
			("compiler/beam_worker_cap_4", 4usize, 5u64),
		] {
			verify_worker_case(name, &region, cap, seed, &client, limits)?;
			let beam = BeamOptions::new(1, 1, 32, cap)?;
			bench_stage(criterion, name, &region, |input| -> Result<_> {
				Ok(Optimizer::from_region(input, &[], config.clone())?
					.search_with_workers(beam, &client, seed, limits)?)
			})?;
		}
		Ok(())
	}
}

pub fn benchmarks(criterion: &mut Criterion) -> Result<()> {
	local_benchmarks(criterion)?;
	#[cfg(all(feature = "workers", target_os = "linux"))]
	worker_cases::benchmarks(criterion)?;
	Ok(())
}
