#![cfg(all(feature = "workers", target_os = "linux"))]
use googletest::{Result, prelude::*};
use quest_compile::optimizer::{Client, WorkerLimits};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::{
	Angle, ApproximationMode, BeamCertificate, BeamMitmStatus, BeamOptions, BeamWorkerDisposition,
	BeamWorkerFamily, CompilerError, CostProfile, DeploymentKind, DeploymentSnapshot, Error, Gate,
	OptimizationLimits, OptimizationOptions, OptimizationTarget, Optimizer, OptimizerInput,
	PassClaim, QuantumRegionBuilder, RBig, StopReason, WorkerError,
};
use std::{
	os::unix::fs::PermissionsExt,
	path::PathBuf,
	sync::atomic::{AtomicUsize, Ordering},
	time::Duration,
};

struct Script {
	path: PathBuf,
}
impl Drop for Script {
	fn drop(&mut self) {
		let _ = std::fs::remove_file(&self.path);
	}
}

fn scripted_worker(body: &str, limits: WorkerLimits) -> Result<(Script, Client)> {
	static NEXT: AtomicUsize = AtomicUsize::new(0);
	let path = std::env::temp_dir().join(format!(
		"quest-beam-schedule-{}-{}-{}",
		std::process::id(),
		body.len(),
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	std::fs::write(&path, body)?;
	std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
	let client = Client::new(path.clone(), limits)?;
	Ok((Script { path }, client))
}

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

fn two_window_circuit() -> quest_compile::Result<quest_compile::QuantumRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.finish()
}

fn single_window_circuit() -> quest_compile::Result<quest_compile::QuantumRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.finish()
}

#[gtest]
fn shared_cap_of_one_and_two_rotates_families_instead_of_fractional_quotas() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
case "$input" in
  *'"gate":"Y"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Y","targets":[0],"controls":[]},{"gate":"Z","targets":[0],"controls":[]},{"gate":"Z","targets":[0],"controls":[]}]},"engine":"keep","precision_bits":256}}}' "$seed" ;;
  *'"gate":"Z"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"X","targets":[0],"controls":[]}]},"engine":"z-to-x","precision_bits":256}}}' "$seed" ;;
  *)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"x-to-z","precision_bits":256}}}' "$seed" ;;
esac
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let program = two_window_circuit()?;

	let one = Optimizer::from_region(program.clone(), &[], clifford_options(1)?)?
		.search_with_workers(
			BeamOptions::new(1, 1, 32, 1)?,
			&client,
			10,
			certified_limits(),
		)?;
	expect_eq!(one.stop_reason(), StopReason::WorkerLimit);
	let one_report = one.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(one_report.worker_requests(), 1);
	let [one_entry] = one_report.worker_trace() else {
		return fail!("expected one trace entry");
	};
	expect_eq!(one_entry.round(), 1);
	expect_eq!(one_entry.parent(), 0);
	expect_eq!(one_entry.family(), BeamWorkerFamily::ZxOrdinary);
	expect_eq!(one_entry.seed(), 10);
	expect_eq!(one_entry.window(), Some((0, 3)));
	expect_eq!(
		one_entry.disposition(),
		&BeamWorkerDisposition::AdmittedImproved
	);

	let two = Optimizer::from_region(program.clone(), &[], clifford_options(1)?)?
		.search_with_workers(
			BeamOptions::new(1, 1, 32, 2)?,
			&client,
			10,
			certified_limits(),
		)?;
	expect_eq!(two.stop_reason(), StopReason::WorkerLimit);
	let two_report = two.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(two_report.worker_requests(), 2);
	let [two_first, two_second] = two_report.worker_trace() else {
		return fail!("expected two trace entries");
	};
	// Slot 0: ZxOrdinary window (0, 3). Slot 1: ExactMitm window (0, 3) (NOT second ZX window).
	expect_eq!(two_first.family(), BeamWorkerFamily::ZxOrdinary);
	expect_eq!(two_first.seed(), 10);
	expect_eq!(two_first.window(), Some((0, 3)));
	expect_eq!(two_second.family(), BeamWorkerFamily::ExactMitm);
	expect_eq!(two_second.seed(), 11);
	expect_eq!(two_second.window(), Some((0, 3)));

	let four = Optimizer::from_region(program, &[], clifford_options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 32, 4)?,
		&client,
		10,
		certified_limits(),
	)?;
	let four_report = four.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(four_report.worker_requests(), 4);
	let four_trace = four_report.worker_trace();
	expect_eq!(
		four_trace
			.iter()
			.map(|entry| (entry.family(), entry.seed(), entry.window()))
			.collect::<Vec<_>>(),
		vec![
			(BeamWorkerFamily::ZxOrdinary, 10, Some((0, 3))),
			(BeamWorkerFamily::ExactMitm, 11, Some((0, 3))),
			(BeamWorkerFamily::ZxOrdinary, 12, Some((4, 7))),
			(BeamWorkerFamily::ExactMitm, 13, Some((4, 7))),
		]
	);
	Ok(())
}

#[gtest]
fn ordinary_zx_runs_before_expanded_sharing_one_turn_and_retaining_losing_trace() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
case "$input" in
  *'"ZxExpanded"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"expanded-win","precision_bits":256}}}' "$seed" ;;
  *'"Zx"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]},{"gate":"X","targets":[0],"controls":[]},{"gate":"X","targets":[0],"controls":[]}]},"engine":"ordinary-lose","precision_bits":256}}}' "$seed" ;;
  *'"ExactMitm"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Failure":{"code":"declined","message":"skip mitm"}}}' "$seed" ;;
  *)
    exit 9 ;;
esac
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], clifford_options(1)?)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 1, 32, 3)?,
		&client,
		0,
		certified_limits(),
	)?;
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 3);
	let [first, second, third] = report.worker_trace() else {
		return fail!("expected three trace entries");
	};
	expect_eq!(first.family(), BeamWorkerFamily::ZxOrdinary);
	expect_eq!(first.seed(), 0);
	expect_eq!(
		first.disposition(),
		&BeamWorkerDisposition::AdmittedNotImproved
	);
	expect_eq!(second.family(), BeamWorkerFamily::ExactMitm);
	expect_eq!(second.seed(), 1);
	expect_true!(matches!(
		second.disposition(),
		BeamWorkerDisposition::Declined { code, .. } if code == "declined"
	));
	expect_eq!(third.family(), BeamWorkerFamily::ZxExpanded);
	expect_eq!(third.seed(), 2);
	expect_eq!(
		third.disposition(),
		&BeamWorkerDisposition::AdmittedImproved
	);
	// Winner evidence keeps only the winning expanded certificate (seed 2), distinct from losing trace.
	let [cert] = report.exact_regions() else {
		return fail!("expected one winner exact certificate");
	};
	expect_eq!(cert.seed, 2);
	let first_step = report.selected_steps().first().ok_or(Error::InvalidId)?;
	expect_true!(matches!(
		report.certificate_for(first_step),
		Some(BeamCertificate::Exact(c)) if c.seed == 2
	));
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn missing_windows_do_not_consume_slots_or_advance_checked_seed() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
case "$input" in
  *'"ApproxMitm"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[]},"engine":"approx-win","precision_bits":256}}}' "$seed" ;;
  *'"Synthesize"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Failure":{"code":"declined","message":"defer"}}}' "$seed" ;;
  *)
    exit 7 ;;
esac
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rx(Angle::radians(0.1)?), &[builder.qubit(0)?], &[])?;
	let base = clifford_options(1)?;
	let configured = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::default(),
		ApproximationMode::local(RBig::from_parts_signed(1.into(), 2.into()))?,
	)?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], configured)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 2, 32, 2)?,
		&client,
		41,
		certified_limits(),
	)?;
	expect_eq!(outcome.stop_reason(), StopReason::Complete);
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 2);
	expect_eq!(report.approx_regions().len(), 1);
	expect_true!(report.local_rotations().is_empty());
	expect_true!(report.cumulative_error().is_some());
	let trace = report.worker_trace();
	expect_eq!(
		trace
			.iter()
			.map(|entry| (entry.family(), entry.seed()))
			.collect::<Vec<_>>(),
		vec![
			(BeamWorkerFamily::RotationSynthesis, 41),
			(BeamWorkerFamily::ApproxMitm, 42),
		]
	);
	expect_true!(matches!(
		trace
			.first()
			.map(quest_compile::BeamWorkerTraceEntry::disposition),
		Some(BeamWorkerDisposition::Declined { .. })
	));
	expect_eq!(
		trace
			.get(1)
			.map(quest_compile::BeamWorkerTraceEntry::disposition),
		Some(&BeamWorkerDisposition::AdmittedImproved)
	);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn zero_dispatch_progress_on_explicit_ordering_keeps_local_improvement() -> Result<()> {
	let marker =
		std::env::temp_dir().join(format!("quest-beam-zero-dispatch-{}", std::process::id()));
	let _ = std::fs::remove_file(&marker);
	let body = format!(
		"#!/bin/sh\ncat >/dev/null\nprintf 'called' > '{}'\nexit 1\n",
		marker.display()
	);
	let (_script, client) = scripted_worker(&body, WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let first = builder.gate(Gate::H, &[q], &[])?;
	let second = builder.gate(Gate::H, &[q], &[])?;
	builder.depend(first, second)?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], clifford_options(1)?)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		u64::MAX,
		certified_limits(),
	)?;
	let called = marker.exists();
	let _ = std::fs::remove_file(&marker);
	expect_false!(called);
	expect_eq!(outcome.stop_reason(), StopReason::Complete);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 0);
	expect_true!(report.worker_trace().is_empty());
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn zero_dispatch_progress_on_missing_windows_keeps_local_improvement() -> Result<()> {
	let marker = std::env::temp_dir().join(format!(
		"quest-beam-zero-dispatch-window-{}",
		std::process::id()
	));
	let _ = std::fs::remove_file(&marker);
	let body = format!(
		"#!/bin/sh\ncat >/dev/null\nprintf 'called' > '{}'\nexit 1\n",
		marker.display()
	);
	let (_script, client) = scripted_worker(&body, WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let p = builder.parameter("p")?;
	let angle = Angle::parameter(p)?;
	builder.gate(Gate::Rx(angle.clone()), &[q], &[])?;
	builder.gate(Gate::Rx(angle.negated()?), &[q], &[])?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[(p, 0.25)], clifford_options(1)?)?;
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 2, 32, 1)?,
		&client,
		u64::MAX,
		certified_limits(),
	)?;
	let called = marker.exists();
	let _ = std::fs::remove_file(&marker);
	expect_false!(called);
	expect_eq!(outcome.stop_reason(), StopReason::Complete);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 0);
	expect_true!(report.worker_trace().is_empty());
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return fail!("expected region output");
	};
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[gtest]
fn multiple_parents_repeat_sweeps_in_stable_parent_order() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
case "$input" in
  *'"gate":"H"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"hxh-to-z","precision_bits":256}}}' "$seed" ;;
  *)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"z-keep","precision_bits":256}}}' "$seed" ;;
esac
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let program = single_window_circuit()?;
	// Round 1 (parent 0, 1 window): 3 dispatches (ZxOrdinary, ExactMitm, ZxExpanded).
	// Round 2 (width 2, two distinct 1-op parents with separate histories):
	//   Sweep 1: (p1, ZxOrdinary), (p1, ExactMitm), (p2, ZxOrdinary), (p2, ExactMitm)
	//   Sweep 2: (p1, ZxExpanded), (p2, ZxExpanded)
	let outcome = Optimizer::from_region(program, &[], clifford_options(1)?)?.search_with_workers(
		BeamOptions::new(2, 2, 128, 9)?,
		&client,
		0,
		certified_limits(),
	)?;
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	let round_two: Vec<_> = report
		.worker_trace()
		.iter()
		.filter(|entry| entry.round() == 2)
		.collect();
	expect_eq!(round_two.len(), 6);
	let first_parent = round_two.first().ok_or(Error::InvalidId)?.parent();
	let second_parent = round_two
		.iter()
		.find(|entry| entry.parent() != first_parent)
		.ok_or(Error::InvalidId)?
		.parent();
	expect_ne!(first_parent, second_parent);
	expect_eq!(
		round_two
			.iter()
			.map(|entry| (entry.parent(), entry.family(), entry.seed()))
			.collect::<Vec<_>>(),
		vec![
			(first_parent, BeamWorkerFamily::ZxOrdinary, 3),
			(first_parent, BeamWorkerFamily::ExactMitm, 4),
			(second_parent, BeamWorkerFamily::ZxOrdinary, 5),
			(second_parent, BeamWorkerFamily::ExactMitm, 6),
			(first_parent, BeamWorkerFamily::ZxExpanded, 7),
			(second_parent, BeamWorkerFamily::ZxExpanded, 8),
		]
	);
	Ok(())
}

#[gtest]
fn declined_window_advances_cursor_and_never_retries_failed_probe() -> Result<()> {
	let log = std::env::temp_dir().join(format!("quest-beam-decline-log-{}", std::process::id()));
	let _ = std::fs::remove_file(&log);
	let body = format!(
		r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
printf '%s\n' "$seed" >> '{}'
case "$input" in
  *'"gate":"X"'*)
    printf '{{"version":3,"seed":%s,"outcome":{{"Failure":{{"code":"nope","message":"skip x"}}}}}}' "$seed" ;;
  *)
    printf '{{"version":3,"seed":%s,"outcome":{{"Candidate":{{"sequence":{{"qubits":1,"operations":[{{"gate":"X","targets":[0],"controls":[]}}]}},"engine":"z-to-x","precision_bits":256}}}}}}' "$seed" ;;
esac
"#,
		log.display()
	);
	let (_script, client) = scripted_worker(&body, WorkerLimits::default())?;
	let outcome = Optimizer::from_region(two_window_circuit()?, &[], clifford_options(1)?)?
		.search_with_workers(
			BeamOptions::new(1, 1, 32, 4)?,
			&client,
			0,
			certified_limits(),
		)?;
	let lines = std::fs::read_to_string(&log)?;
	let _ = std::fs::remove_file(&log);
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(lines.lines().count(), report.worker_requests());
	expect_eq!(report.worker_declines(), 2); // ZxOrdinary(0,3) and ExactMitm(0,3)
	let zx_ordinary_windows: Vec<_> = report
		.worker_trace()
		.iter()
		.filter(|entry| entry.family() == BeamWorkerFamily::ZxOrdinary)
		.map(quest_compile::BeamWorkerTraceEntry::window)
		.collect();
	expect_eq!(zx_ordinary_windows, vec![Some((0, 3)), Some((4, 7))]);
	Ok(())
}

#[gtest]
fn seed_overflow_at_u64_max_allows_first_dispatch_and_errors_on_second() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"max-seed","precision_bits":256}}}' "$seed"
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let program = builder.finish()?;

	let single = Optimizer::from_region(program.clone(), &[], clifford_options(1)?)?
		.search_with_workers(
			BeamOptions::new(1, 1, 16, 1)?,
			&client,
			u64::MAX,
			certified_limits(),
		)?;
	let report = single.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 1);
	let [single_entry] = report.worker_trace() else {
		return fail!("expected one trace entry");
	};
	expect_eq!(single_entry.seed(), u64::MAX);

	let overflow = Optimizer::from_region(program, &[], clifford_options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 2)?,
		&client,
		u64::MAX,
		certified_limits(),
	);
	expect_true!(matches!(
		overflow,
		Err(CompilerError::Semantic(Error::Budget("beam worker seed")))
	));
	Ok(())
}

#[gtest]
fn mitm_non_candidate_outcomes_are_retained_in_trace_and_statuses() -> Result<()> {
	for (label, wire, expected_match) in [
		("none", r#"{"NoCandidate":{"explored":5}}"#, 0u8),
		(
			"incomplete",
			r#"{"Incomplete":{"reason":"budget","explored":6}}"#,
			1,
		),
		("exhausted", r#"{"Exhausted":{"explored":7}}"#, 2),
		(
			"unresolved",
			r#"{"Unresolved":{"precision_bits":512,"explored":8}}"#,
			3,
		),
	] {
		let body = format!(
			r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
case "$input" in
  *'"ExactMitm"'*)
    printf '{{"version":3,"seed":%s,"outcome":{wire}}}' "$seed" ;;
  *)
    printf '{{"version":3,"seed":%s,"outcome":{{"Failure":{{"code":"skip","message":"{label}"}}}}}}' "$seed" ;;
esac
"#
		);
		let (_script, client) = scripted_worker(&body, WorkerLimits::default())?;
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		builder.gate(Gate::H, &[q], &[])?;
		let outcome = Optimizer::from_region(builder.finish()?, &[], clifford_options(1)?)?
			.search_with_workers(
				BeamOptions::new(1, 1, 16, 2)?,
				&client,
				7,
				certified_limits(),
			)?;
		let report = outcome.search_report().ok_or(Error::InvalidId)?;
		let mitm_entry = report
			.worker_trace()
			.iter()
			.find(|entry| entry.family() == BeamWorkerFamily::ExactMitm)
			.ok_or(Error::InvalidId)?;
		expect_eq!(mitm_entry.seed(), 8);
		let matches_expected = matches!(
			(expected_match, mitm_entry.disposition()),
			(
				0,
				BeamWorkerDisposition::MitmOutcome(BeamMitmStatus::NoCandidate { explored: 5 }),
			) | (
				1,
				BeamWorkerDisposition::MitmOutcome(BeamMitmStatus::Incomplete { explored: 6, .. }),
			) | (
				2,
				BeamWorkerDisposition::MitmOutcome(BeamMitmStatus::Exhausted { explored: 7 }),
			) | (
				3,
				BeamWorkerDisposition::MitmOutcome(BeamMitmStatus::Unresolved {
					precision_bits: 512,
					explored: 8,
				}),
			)
		);
		expect_true!(matches_expected);
		expect_eq!(report.exact_mitm_statuses().len(), 1);
	}
	Ok(())
}

#[gtest]
fn forged_proof_and_malformed_reply_remain_hard_errors() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	let program = builder.finish()?;

	let (_forged_script, forged_client) = scripted_worker(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[]},\"engine\":\"forged\",\"precision_bits\":0}}}'\n",
		WorkerLimits::default(),
	)?;
	expect_true!(matches!(
		Optimizer::from_region(program.clone(), &[], clifford_options(1)?)?.search_with_workers(
			BeamOptions::new(1, 1, 16, 1)?,
			&forged_client,
			0,
			certified_limits(),
		),
		Err(CompilerError::Worker(WorkerError::Worker(
			quest_compile::optimizer::Error::Verification(_)
		)))
	));

	let (_wire_script, wire_client) = scripted_worker(
		"#!/bin/sh\ncat >/dev/null\nprintf 'not-json'\n",
		WorkerLimits::default(),
	)?;
	expect_true!(matches!(
		Optimizer::from_region(program, &[], clifford_options(1)?)?.search_with_workers(
			BeamOptions::new(1, 1, 16, 1)?,
			&wire_client,
			0,
			certified_limits(),
		),
		Err(CompilerError::Worker(WorkerError::Worker(
			quest_compile::optimizer::Error::Wire(_)
		)))
	));
	Ok(())
}

#[gtest]
fn timeout_records_slot_seed_and_trace_while_preserving_prior_result_and_releasing_leases()
-> Result<()> {
	let (_script, client) = scripted_worker(
		"#!/bin/sh\ncat >/dev/null\nsleep 2\n",
		WorkerLimits {
			wall_time: Duration::from_millis(100),
			..WorkerLimits::default()
		},
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], clifford_options(1)?)?;
	let ledger = optimizer.ledger().clone();
	let outcome = optimizer.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		19,
		certified_limits(),
	)?;
	expect_eq!(outcome.stop_reason(), StopReason::Timeout);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 1);
	let [entry] = report.worker_trace() else {
		return fail!("expected one timeout trace entry");
	};
	expect_eq!(entry.round(), 1);
	expect_eq!(entry.parent(), 0);
	expect_eq!(entry.seed(), 19);
	expect_eq!(entry.disposition(), &BeamWorkerDisposition::Timeout);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return fail!("expected region output");
	};
	expect_true!(bound.instructions().is_empty());
	bound.plan()?;
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn local_work_continues_after_worker_cap_and_work_limit_takes_precedence() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
case "$input" in
  *'"gate":"Z"'*)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[]},"engine":"hx-hz-id","precision_bits":256}}}' "$seed" ;;
  *)
    printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"x-to-z","precision_bits":256}}}' "$seed" ;;
esac
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let program = builder.finish()?;

	// Cap of 1 worker request: round 1 hits WorkerLimit on slot 0, yet round 2
	// still runs local exact cleanup and reduces `Z Z | H H` -> `|`.
	let outcome = Optimizer::from_region(program.clone(), &[], clifford_options(1)?)?
		.search_with_workers(
			BeamOptions::new(1, 2, 128, 1)?,
			&client,
			0,
			certified_limits(),
		)?;
	expect_eq!(outcome.stop_reason(), StopReason::WorkerLimit);
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 1);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return fail!("expected region output");
	};
	expect_eq!(bound.instructions().len(), 1);

	// Tight work limit after the single worker dispatch: WorkLimit takes precedence over WorkerLimit.
	let base = clifford_options(1)?;
	let mut saw_work_limit_precedence = false;
	for max_work in (1_000_000..=1_400_000).step_by(5_000) {
		let configured = OptimizationOptions::new(
			base.target().clone(),
			OptimizationLimits::new(max_work, 256 * 1024 * 1024)?,
			ApproximationMode::Disabled,
		)?;
		let optimizer = match Optimizer::from_region(program.clone(), &[], configured) {
			Ok(value) => value,
			Err(Error::WorkLimit | Error::StorageLimit) => continue,
			Err(error) => return Err(error.into()),
		};
		let result = optimizer.search_with_workers(
			BeamOptions::new(1, 2, 128, 1)?,
			&client,
			0,
			certified_limits(),
		)?;
		let report = result.search_report().ok_or(Error::InvalidId)?;
		if report.worker_requests() == 1 && result.stop_reason() == StopReason::WorkLimit {
			let OptimizerInput::Region { bound, .. } = result.into_input() else {
				return fail!("expected region output");
			};
			bound.plan()?;
			saw_work_limit_precedence = true;
			break;
		}
	}
	expect_true!(saw_work_limit_precedence);
	Ok(())
}

#[gtest]
fn candidate_cap_hit_mid_sweep_reports_candidate_limit_not_worker_limit() -> Result<()> {
	let script = r#"#!/bin/sh
input=$(cat)
seed=$(printf '%s' "$input" | sed -n 's/.*"seed":\([0-9]*\).*/\1/p')
printf '{"version":3,"seed":%s,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[{"gate":"Z","targets":[0],"controls":[]}]},"engine":"x-to-z","precision_bits":256}}}' "$seed"
"#;
	let (_script, client) = scripted_worker(script, WorkerLimits::default())?;
	let program = single_window_circuit()?;

	// Local generators (Exact, Gaussian, Pmh, Parity) + bound parity generate 5 candidates.
	// With candidates=6 and workers=4, ZxOrdinary takes the 6th candidate slot and 1st worker
	// slot; ExactMitm then sees candidate exhaustion mid-sweep with 3 worker slots still free.
	let outcome = Optimizer::from_region(program, &[], clifford_options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 6, 4)?,
		&client,
		10,
		certified_limits(),
	)?;
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.generated(), 6);
	expect_eq!(report.worker_requests(), 1);
	expect_eq!(outcome.stop_reason(), StopReason::CandidateLimit);
	Ok(())
}

fn certified_limits() -> quest_math::Limits {
	// Smaller proof allowance so multi-dispatch sweep tests can hold multiple
	// live proof leases within the default 256 MiB optimizer ledger.
	quest_math::Limits {
		bytes: 8 * 1024 * 1024,
		..quest_math::Limits::default()
	}
}
