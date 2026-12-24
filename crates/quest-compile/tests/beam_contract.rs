use googletest::{Result, prelude::*};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::{
	ApproximationMode, BeamOptions, BoundGate, CostProfile, DeploymentKind, DeploymentSnapshot,
	Gate, NativeWeights, Operation, OptimizationLimits, OptimizationOptions, OptimizationTarget,
	Optimizer, OptimizerInput, PassClaim, QuantumRegionBuilder,
};

fn options(width: usize) -> quest_compile::Result<OptimizationOptions> {
	let amplitudes = 1u64
		.checked_shl(u32::try_from(width).map_err(|_| quest_compile::Error::Budget("test width"))?)
		.ok_or(quest_compile::Error::Budget("test width"))?;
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

fn distributed_optimizers(
	gates: [Gate; 2],
	profile: CostProfile,
) -> quest_compile::Result<[Optimizer; 2]> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, true, false, 0, 2, 2)?;
	let options = OptimizationOptions::new(
		OptimizationTarget::once(deployment, profile)?,
		OptimizationLimits::default(),
		ApproximationMode::Disabled,
	)?;
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	for gate in gates {
		builder.gate(gate, &[builder.qubit(1)?], &[])?;
	}
	let region = builder.finish()?;
	let bound = region.clone().bind(&[])?;
	Ok([
		Optimizer::from_region(region, &[], options.clone())?,
		Optimizer::from_bound(bound, options)?,
	])
}

fn check_published_h_gates(input: OptimizerInput, expected: usize) -> Result<()> {
	let (OptimizerInput::Region { bound, .. } | OptimizerInput::Bound(bound)) = input else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), expected);
	for instruction in bound.instructions() {
		expect_true!(matches!(
			instruction.operation(),
			Operation::Gate { gate: BoundGate::H, targets, controls }
				if matches!(targets.as_ref(), [wire] if wire.index() == 1) && controls.is_empty()
		));
	}
	Ok(())
}

#[gtest]
fn distributed_beam_keeps_both_h_gates_when_cancellation_changes_the_trace() -> Result<()> {
	use quest_compile::StopReason;
	for profile in [
		CostProfile::CliffordTV2,
		CostProfile::NativeV2(NativeWeights::default()),
	] {
		for optimizer in distributed_optimizers([Gate::H, Gate::H], profile)? {
			let outcome = optimizer.search(BeamOptions::default())?;
			let report = outcome
				.search_report()
				.ok_or(quest_compile::Error::InvalidId)?;
			expect_eq!(outcome.stop_reason(), StopReason::Unscorable);
			expect_gt!(report.unscorable_comparisons(), 0);
			expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
			check_published_h_gates(outcome.into_input(), 2)?;
		}
	}
	Ok(())
}

#[gtest]
fn distributed_clifford_beam_removes_an_identity_with_an_unchanged_trace() -> Result<()> {
	for optimizer in distributed_optimizers([Gate::H, Gate::Id], CostProfile::CliffordTV2)? {
		let outcome = optimizer.search(BeamOptions::default())?;
		expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
		check_published_h_gates(outcome.into_input(), 1)?;
	}
	Ok(())
}

#[gtest]
fn deterministic_beam_publishes_verified_exact_improvement() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let optimizer = Optimizer::from_region(builder.finish()?, &[], options(1)?)?;
	let outcome = optimizer.search(BeamOptions::default())?;
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	expect_gt!(
		outcome
			.search_report()
			.ok_or(quest_compile::Error::InvalidId)?
			.generated(),
		0
	);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[gtest]
fn beam_admits_replayed_longer_linear_candidate_before_scoring() -> Result<()> {
	use quest_compile::{Control, ControlState};
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	for (control, target) in [(0, 1), (1, 2), (2, 0)] {
		builder.gate(
			Gate::X,
			&[builder.qubit(target)?],
			&[Control::new(builder.qubit(control)?, ControlState::One)],
		)?;
	}
	let outcome = Optimizer::from_region(builder.finish()?, &[], options(3)?)?
		.search(BeamOptions::default())?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_gt!(report.maximum_frontier_operations(), 3);
	expect_gt!(report.admitted(), 0);
	Ok(())
}

#[gtest]
fn native_baseline_and_algebraic_prefix_both_publish_rounded_products() -> Result<()> {
	use quest_compile::{Error, OptimizerSnapshot, RBig};
	for prefix in [false, true] {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		if prefix {
			builder.gate(Gate::H, &[q], &[])?;
			builder.gate(Gate::H, &[q], &[])?;
			builder.barrier(&[q])?;
		}
		builder.gate(Gate::H, &[q], &[])?;
		builder.gate(Gate::X, &[q], &[])?;
		let region = builder.finish()?;
		for mode in [
			ApproximationMode::Disabled,
			ApproximationMode::local(RBig::from(1))?,
		] {
			let target = OptimizationTarget::once(
				options(1)?.target().deployment(),
				CostProfile::NativeV2(NativeWeights::default()),
			)?;
			let config = OptimizationOptions::new(target, OptimizationLimits::default(), mode)?;
			let bound = region.clone().bind(&[])?;
			let id = bound.snapshot_id();
			for optimizer in [
				Optimizer::from_region(region.clone(), &[], config.clone())?,
				Optimizer::from_bound(bound, config)?,
			] {
				let input = optimizer.snapshot_id();
				let outcome = optimizer.search(BeamOptions::default())?;
				let claim = *outcome.claim();
				expect_eq!(claim.kind(), PassClaim::NumericalRounding);
				expect_eq!(outcome.source_snapshot_id(), Some(region.snapshot_id()));
				let report = outcome.search_report().ok_or(Error::InvalidId)?;
				expect_eq!(claim.input(), input);
				let steps = report.selected_steps();
				if prefix {
					let [exact, numerical] = steps else {
						return fail!("expected exact and rounded steps");
					};
					expect_eq!(exact.input(), claim.input());
					expect_eq!(exact.kind(), PassClaim::ExactAlgebra);
					expect_eq!(exact.output(), numerical.input());
					expect_eq!(numerical.kind(), PassClaim::NumericalRounding);
					expect_eq!(numerical.output(), claim.output());
				} else {
					expect_eq!(steps, &[claim]);
				}
				let bound = match outcome.into_input() {
					OptimizerInput::Region { bound, .. } => bound,
					OptimizerInput::Bound(bound) => {
						expect_eq!(claim.input(), OptimizerSnapshot::Bound(id));
						bound
					}
					OptimizerInput::VerifiedStructured(_) => {
						return fail!("expected finite program");
					}
				};
				expect_eq!(
					claim.output(),
					OptimizerSnapshot::Bound(bound.snapshot_id())
				);
				expect_eq!(bound.instructions().len(), if prefix { 2 } else { 1 });
				expect_true!(
					bound
						.instructions()
						.iter()
						.any(|op| matches!(op.operation(), Operation::Numerical { .. }))
				);
			}
		}
	}
	Ok(())
}

#[gtest]
fn ideal_source_remains_original_binding_authority() -> Result<()> {
	use quest_compile::Angle;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let p = builder.parameter("p")?;
	let angle = Angle::parameter(p)?;
	builder.gate(Gate::Rx(angle.clone()), &[builder.qubit(0)?], &[])?;
	builder.gate(Gate::Rx(angle.negated()?), &[builder.qubit(0)?], &[])?;
	let original = builder.finish()?;
	let original_snapshot = original.snapshot_id();
	let outcome = Optimizer::from_region(original, &[(p, 0.0)], options(1)?)?
		.search(BeamOptions::default())?;
	let OptimizerInput::Region { source, bound } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(source.snapshot_id(), original_snapshot);
	expect_eq!(source.schedule().len(), 2);
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[gtest]
fn bound_entry_rewrites_discrete_clifford_window() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let original = builder.finish()?.bind(&[])?;
	let source_snapshot = original.source_snapshot_id();
	let outcome = Optimizer::from_bound(original, options(1)?)?.search(BeamOptions::default())?;
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	let OptimizerInput::Bound(bound) = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.source_snapshot_id(), source_snapshot);
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[gtest]
fn bound_entry_uses_exact_phase_targets() -> Result<()> {
	use quest_compile::Angle;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(Angle::pi(1, 2)?), &[builder.qubit(0)?], &[])?;
	builder.gate(Gate::Rz(Angle::pi(-1, 2)?), &[builder.qubit(0)?], &[])?;
	let original = builder.finish()?.bind(&[])?;
	let outcome = Optimizer::from_bound(original, options(1)?)?.search(BeamOptions::default())?;
	let OptimizerInput::Bound(bound) = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[gtest]
fn bound_work_exhaustion_keeps_original_snapshot() -> Result<()> {
	use quest_compile::StopReason;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let original = builder.finish()?.bind(&[])?;
	let snapshot = original.snapshot_id();
	let base = options(1)?;
	let limited = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::new(5_000, 256 * 1024 * 1024)?,
		ApproximationMode::Disabled,
	)?;
	let outcome = Optimizer::from_bound(original, limited)?.search(BeamOptions::default())?;
	expect_eq!(outcome.stop_reason(), StopReason::WorkLimit);
	expect_eq!(
		outcome.snapshot_id(),
		quest_compile::OptimizerSnapshot::Bound(snapshot)
	);
	Ok(())
}

#[gtest]
fn beam_reports_round_and_candidate_caps_without_losing_best() -> Result<()> {
	use quest_compile::StopReason;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let ideal = builder.finish()?;
	let round = Optimizer::from_region(ideal.clone(), &[], options(1)?)?
		.search(BeamOptions::new(1, 1, 128, 1)?)?;
	expect_eq!(round.stop_reason(), StopReason::RoundLimit);
	expect_eq!(round.claim().kind(), PassClaim::ExactAlgebra);
	let candidate =
		Optimizer::from_region(ideal, &[], options(1)?)?.search(BeamOptions::new(1, 8, 1, 1)?)?;
	expect_eq!(candidate.stop_reason(), StopReason::CandidateLimit);
	expect_eq!(candidate.claim().kind(), PassClaim::ExactAlgebra);
	Ok(())
}

#[gtest]
fn tied_rewrites_deduplicate_and_search_terminates_deterministically() -> Result<()> {
	use quest_compile::StopReason;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let ideal = builder.finish()?;
	let first =
		Optimizer::from_region(ideal.clone(), &[], options(1)?)?.search(BeamOptions::default())?;
	let second = Optimizer::from_region(ideal, &[], options(1)?)?.search(BeamOptions::default())?;
	let first_report = first
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	let second_report = second
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(first.stop_reason(), StopReason::Complete);
	expect_eq!(second.stop_reason(), StopReason::Complete);
	expect_eq!(first_report.rounds(), second_report.rounds());
	expect_eq!(first_report.generated(), second_report.generated());
	expect_lt!(first_report.rounds(), BeamOptions::default().rounds());
	let OptimizerInput::Region {
		bound: first_bound, ..
	} = first.into_input()
	else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	let OptimizerInput::Region {
		bound: second_bound,
		..
	} = second.into_input()
	else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(first_bound.instructions().len(), 0);
	expect_eq!(second_bound.instructions().len(), 0);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
fn worker_script(body: &str) -> Result<(std::path::PathBuf, quest_compile::optimizer::Client)> {
	use std::os::unix::fs::PermissionsExt;
	use std::sync::atomic::{AtomicUsize, Ordering};
	static NEXT_SCRIPT: AtomicUsize = AtomicUsize::new(0);
	let path = std::env::temp_dir().join(format!(
		"quest-beam-worker-{}-{}-{}",
		std::process::id(),
		body.len(),
		NEXT_SCRIPT.fetch_add(1, Ordering::Relaxed),
	));
	std::fs::write(&path, body)?;
	std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
	let client = quest_compile::optimizer::Client::new(
		path.clone(),
		quest_compile::optimizer::WorkerLimits::default(),
	)?;
	Ok((path, client))
}

#[cfg(all(feature = "workers", target_os = "linux"))]
fn worker_input() -> quest_compile::Result<quest_compile::QuantumRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.finish()
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn worker_search_retains_exact_certificate_and_original_authority() -> Result<()> {
	let (path, client) = worker_script(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"Z\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"beam-fixture\",\"precision_bits\":256}}}'\n",
	)?;
	let original = worker_input()?;
	let snapshot = original.snapshot_id();
	let result = Optimizer::from_region(original, &[], options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	expect_ge!(
		outcome.budget().retained_bytes,
		u64::try_from(quest_math::Limits::default().bytes)?,
	);
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 1);
	expect_eq!(report.exact_regions().len(), 1);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactReplayed);
	let OptimizerInput::Region { source, bound } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(source.snapshot_id(), snapshot);
	expect_eq!(bound.instructions().len(), 1);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn bound_worker_search_uses_discrete_source_and_preserves_bound_authority() -> Result<()> {
	let (path, client) = worker_script(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"Z\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"beam-bound-fixture\",\"precision_bits\":256}}}'\n",
	)?;
	let original = worker_input()?.bind(&[])?;
	let source_snapshot = original.source_snapshot_id();
	let result = Optimizer::from_bound(original, options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 1);
	expect_eq!(report.exact_regions().len(), 1);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactReplayed);
	let OptimizerInput::Bound(bound) = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.source_snapshot_id(), source_snapshot);
	expect_eq!(bound.instructions().len(), 1);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn synthesis_keeps_local_certificate_and_exact_cumulative_allowance() -> Result<()> {
	use quest_compile::{Angle, RBig};
	let (path, client) = worker_script(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[]},\"engine\":\"beam-approx-fixture\",\"precision_bits\":256}}}'\n",
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rx(Angle::radians(0.1)?), &[builder.qubit(0)?], &[])?;
	let base = options(1)?;
	let budget = RBig::from_parts_signed(1.into(), 2.into());
	let configured = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::default(),
		ApproximationMode::local(budget.clone())?,
	)?;
	let result = Optimizer::from_region(builder.finish()?, &[], configured)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(outcome.claim().kind(), PassClaim::LocalCertified);
	expect_eq!(report.local_rotations().len(), 1);
	expect_true!(
		report
			.cumulative_error()
			.is_some_and(|value| value <= &budget)
	);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn certified_prefix_survives_native_selection_with_its_own_scope() -> Result<()> {
	use quest_compile::{Angle, BeamCertificate, Error, RBig};
	let (path, client) = worker_script(
		r#"#!/bin/sh
cat >/dev/null
printf '%s' '{"version":3,"seed":0,"outcome":{"Candidate":{"sequence":{"qubits":1,"operations":[]},"engine":"beam-approx-fixture","precision_bits":256}}}'
"#,
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::Rz(Angle::radians(0.1)?), &[q], &[])?;
	builder.barrier(&[q])?;
	for theta in [0.2, 0.3] {
		builder.gate(
			Gate::U {
				theta: Angle::radians(theta)?,
				phi: Angle::radians(0.4)?,
				lambda: Angle::radians(0.5)?,
			},
			&[q],
			&[],
		)?;
	}
	let source = builder.finish()?;
	let budget = RBig::from_parts_signed(1.into(), 2.into());
	for mode in [
		ApproximationMode::local(budget.clone())?,
		ApproximationMode::global(budget.clone())?,
	] {
		let global = matches!(mode, ApproximationMode::Global(_));
		let target = OptimizationTarget::once(
			options(1)?.target().deployment(),
			CostProfile::NativeV2(NativeWeights::default()),
		)?;
		let config = OptimizationOptions::new(target, OptimizationLimits::default(), mode)?;
		let outcome = Optimizer::from_region(source.clone(), &[], config)?.search_with_workers(
			BeamOptions::new(1, 1, 16, 1)?,
			&client,
			0,
			quest_math::Limits::default(),
		)?;
		let report = outcome.search_report().ok_or(Error::InvalidId)?;
		let first = report.selected_steps().first().ok_or(Error::InvalidId)?;
		let Some(BeamCertificate::Rotation(rotation)) = report.certificate_for(first) else {
			return fail!("expected the certificate of the accepted rotation");
		};
		expect_true!(rotation.certificate.candidate().operations.is_empty());
		expect_eq!(first.input(), outcome.claim().input());
		if global {
			expect_eq!(report.selected_steps(), &[*outcome.claim()]);
			expect_eq!(outcome.claim().kind(), PassClaim::GlobalCertified);
			expect_true!(
				report
					.operator_error_bound()
					.is_some_and(|value| value <= &budget)
			);
		} else {
			let [local, rounded] = report.selected_steps() else {
				return fail!("expected synthesis followed by fusion");
			};
			expect_eq!(local.kind(), PassClaim::LocalCertified);
			expect_eq!(local.output(), rounded.input());
			expect_eq!(rounded.output(), outcome.claim().output());
			expect_eq!(outcome.claim().kind(), PassClaim::NumericalRounding);
			expect_true!(report.certificate_for(rounded).is_none());
			expect_true!(report.operator_error_bound().is_none());
			expect_true!(report.cumulative_error().is_some());
		}
	}
	std::fs::remove_file(path)?;
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn rational_pi_rotation_does_not_spend_exact_mitm_slot_before_synthesis() -> Result<()> {
	use quest_compile::{Angle, RBig};
	let (path, client) = worker_script(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[]},\"engine\":\"beam-rational-synthesis\",\"precision_bits\":256}}}'\n",
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rx(Angle::pi(1, 100)?), &[builder.qubit(0)?], &[])?;
	let base = options(1)?;
	let configured = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::default(),
		ApproximationMode::local(RBig::from_parts_signed(1.into(), 2.into()))?,
	)?;
	let result = Optimizer::from_region(builder.finish()?, &[], configured)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 1);
	expect_eq!(report.local_rotations().len(), 1);
	expect_eq!(outcome.claim().kind(), PassClaim::LocalCertified);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn beam_keeps_parent_certified_exact_mitm_region() -> Result<()> {
	use quest_compile::BeamMitmStatus;
	let (path, client) = worker_script(
		"#!/bin/sh\ninput=$(cat)\ncase \"$input\" in *ExactMitm*) printf '%s' '{\"version\":3,\"seed\":1,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"Z\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"beam-mitm\",\"precision_bits\":256}}}' ;; *) printf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"H\",\"targets\":[0],\"controls\":[]},{\"gate\":\"X\",\"targets\":[0],\"controls\":[]},{\"gate\":\"H\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"beam-zx-nochange\",\"precision_bits\":256}}}' ;; esac\n",
	)?;
	let result = Optimizer::from_region(worker_input()?, &[], options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 2)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 2);
	expect_true!(matches!(
		report.exact_mitm_statuses(),
		[BeamMitmStatus::Candidate { .. }]
	));
	expect_eq!(report.exact_regions().len(), 1);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactReplayed);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), 1);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn pure_phase_window_reaches_exact_mitm_after_zx() -> Result<()> {
	use quest_compile::{Angle, BeamMitmStatus};
	let (path, client) = worker_script(
		"#!/bin/sh\ninput=$(cat)\ncase \"$input\" in *ExactMitm*) seed=1 ;; *) seed=0 ;; esac\nprintf '{\"version\":3,\"seed\":%s,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"T\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"beam-phase\",\"precision_bits\":256}}}' \"$seed\"\n",
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Phase(Angle::pi(1, 4)?), &[builder.qubit(0)?], &[])?;
	let result = Optimizer::from_region(builder.finish()?, &[], options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 2)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	expect_true!(matches!(
		outcome
			.search_report()
			.ok_or(quest_compile::Error::InvalidId)?
			.exact_mitm_statuses(),
		[BeamMitmStatus::Candidate { .. }]
	));
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn beam_keeps_parent_certified_approx_mitm_region_and_rational_budget() -> Result<()> {
	use quest_compile::{Angle, BeamMitmStatus, RBig};
	let (path, client) = worker_script(
		"#!/bin/sh\ninput=$(cat)\ncase \"$input\" in *ApproxMitm*) printf '%s' '{\"version\":3,\"seed\":1,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[]},\"engine\":\"beam-approx-mitm\",\"precision_bits\":256}}}' ;; *) printf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Failure\":{\"code\":\"declined\",\"message\":\"use MITM\"}}}' ;; esac\n",
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rx(Angle::radians(0.1)?), &[builder.qubit(0)?], &[])?;
	let budget = RBig::from_parts_signed(1.into(), 2.into());
	let base = options(1)?;
	let configured = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::default(),
		ApproximationMode::local(budget.clone())?,
	)?;
	let result = Optimizer::from_region(builder.finish()?, &[], configured)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 2)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(outcome.claim().kind(), PassClaim::LocalCertified);
	expect_true!(matches!(
		report.approx_mitm_statuses(),
		[BeamMitmStatus::Candidate { .. }]
	));
	expect_eq!(report.approx_regions().len(), 1);
	expect_true!(
		report
			.cumulative_error()
			.is_some_and(|value| value <= &budget)
	);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), 0);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn approximation_across_rounds_spends_one_exact_budget_against_original() -> Result<()> {
	use quest_compile::{Angle, RBig};
	let (path, client) = worker_script(
		"#!/bin/sh\ninput=$(cat)\nseed=$(printf '%s' \"$input\" | sed -n 's/.*\"seed\":\\([0-9]*\\).*/\\1/p')\ncase \"$input\" in *ApproxMitm*) printf '{\"version\":3,\"seed\":%s,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[]},\"engine\":\"beam-two-round\",\"precision_bits\":256}}}' \"$seed\" ;; *) printf '{\"version\":3,\"seed\":%s,\"outcome\":{\"Failure\":{\"code\":\"declined\",\"message\":\"use MITM\"}}}' \"$seed\" ;; esac\n",
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 1)?;
	let q = builder.qubit(0)?;
	let bit = builder.bit(0)?;
	builder.gate(Gate::Rx(Angle::radians(0.1)?), &[q], &[])?;
	builder.measure(q, bit)?;
	builder.gate(Gate::Rx(Angle::radians(0.1)?), &[q], &[])?;
	let budget = RBig::from(1);
	let base = options(1)?;
	let configured = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::default(),
		ApproximationMode::local(budget.clone())?,
	)?;
	let result = Optimizer::from_region(builder.finish()?, &[], configured)?.search_with_workers(
		BeamOptions::new(1, 3, 32, 4)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome
		.search_report()
		.ok_or(quest_compile::Error::InvalidId)?;
	expect_eq!(outcome.claim().kind(), PassClaim::LocalCertified);
	expect_eq!(report.approx_regions().len(), 2);
	let [first, second] = report.selected_steps() else {
		return fail!("expected two distinct selected replacements");
	};
	expect_eq!(first.output(), second.input());
	expect_true!(report.operator_error_bound().is_none());
	for (step, expected) in report.selected_steps().iter().zip(report.approx_regions()) {
		let Some(quest_compile::BeamCertificate::Approximate(certificate)) =
			report.certificate_for(step)
		else {
			return fail!("missing certificate for a selected replacement");
		};
		expect_eq!(certificate.occurrence, expected.occurrence);
	}
	expect_true!(
		report
			.cumulative_error()
			.is_some_and(|value| value <= &budget)
	);
	let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
		return Err(quest_compile::Error::InvalidId.into());
	};
	expect_eq!(bound.instructions().len(), 1);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn mitm_shortlist_exhaustion_is_incomplete_even_with_original_best() -> Result<()> {
	use quest_compile::{Angle, BeamMitmStatus, RBig, StopReason};
	let (path, client) = worker_script(
		"#!/bin/sh\ninput=$(cat)\ncase \"$input\" in *ApproxMitm*) printf '%s' '{\"version\":3,\"seed\":1,\"outcome\":{\"Exhausted\":{\"explored\":4}}}' ;; *) printf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Failure\":{\"code\":\"declined\",\"message\":\"use MITM\"}}}' ;; esac\n",
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rx(Angle::radians(0.1)?), &[builder.qubit(0)?], &[])?;
	let base = options(1)?;
	let configured = OptimizationOptions::new(
		base.target().clone(),
		OptimizationLimits::default(),
		ApproximationMode::local(RBig::from(1))?,
	)?;
	let result = Optimizer::from_region(builder.finish()?, &[], configured)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 2)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	expect_eq!(outcome.stop_reason(), StopReason::GeneratorLimit);
	expect_true!(matches!(
		outcome
			.search_report()
			.ok_or(quest_compile::Error::InvalidId)?
			.approx_mitm_statuses(),
		[BeamMitmStatus::Exhausted { explored: 4 }]
	));
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn budget_after_zx_worker_proof_returns_a_complete_prior_publication() -> Result<()> {
	use quest_compile::{Error, StopReason};
	let marker = std::env::temp_dir().join(format!("quest-beam-proof-call-{}", std::process::id()));
	let mut script = format!(
		"#!/bin/sh\ncat >/dev/null\nprintf 'called' > '{}'\n",
		marker.display()
	);
	script.push_str("printf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"Z\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"beam-budget-fixture\",\"precision_bits\":256}}}'\n");
	let (path, client) = worker_script(&script)?;
	let base = options(1)?;
	let mut witnessed = false;
	for max_work in (1_000_000..=1_400_000).step_by(5_000) {
		let _ = std::fs::remove_file(&marker);
		let configured = OptimizationOptions::new(
			base.target().clone(),
			OptimizationLimits::new(max_work, 256 * 1024 * 1024)?,
			ApproximationMode::Disabled,
		)?;
		let optimizer = match Optimizer::from_region(worker_input()?, &[], configured) {
			Ok(value) => value,
			Err(Error::WorkLimit | Error::StorageLimit) => continue,
			Err(error) => return Err(error.into()),
		};
		let outcome = optimizer.search_with_workers(
			BeamOptions::new(1, 1, 16, 1)?,
			&client,
			0,
			quest_math::Limits::default(),
		)?;
		let requests = outcome
			.search_report()
			.ok_or(Error::InvalidId)?
			.worker_requests();
		if requests > 0 && marker.exists() && outcome.stop_reason() == StopReason::WorkLimit {
			let OptimizerInput::Region { bound, .. } = outcome.into_input() else {
				return Err(Error::InvalidId.into());
			};
			bound.plan()?;
			witnessed = true;
			break;
		}
	}
	let _ = std::fs::remove_file(path);
	let _ = std::fs::remove_file(marker);
	expect_true!(witnessed);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn forged_worker_envelope_is_a_typed_error() -> Result<()> {
	let (path, client) = worker_script(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":999,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"Z\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"forged-fixture\",\"precision_bits\":256}}}'\n",
	)?;
	let result = Optimizer::from_region(worker_input()?, &[], options(1)?)?.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	expect_true!(matches!(
		result,
		Err(quest_compile::CompilerError::Worker(
			quest_compile::WorkerError::Worker(quest_compile::optimizer::Error::Envelope)
		))
	));
	Ok(())
}

#[gtest]
fn opaque_measurements_retain_the_input_when_no_trace_can_be_built() -> Result<()> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, true, false, 0, 2, 2)?;
	for profile in [CostProfile::default(), CostProfile::CliffordTV2] {
		let options = OptimizationOptions::new(
			OptimizationTarget::once(deployment, profile)?,
			OptimizationLimits::default(),
			ApproximationMode::Disabled,
		)?;
		let mut builder = QuantumRegionBuilder::new(2, 1)?;
		builder.measure(builder.qubit(0)?, builder.bit(0)?)?;
		let region = builder.finish()?;
		let bound = region.clone().bind(&[])?;
		let snapshot = bound.snapshot_id();
		for optimizer in [
			Optimizer::from_region(region, &[], options.clone())?,
			Optimizer::from_bound(bound, options)?,
		] {
			let outcome = optimizer.search(BeamOptions::default())?;
			expect_eq!(outcome.stop_reason(), quest_compile::StopReason::Unscorable);
			expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
			match outcome.into_input() {
				OptimizerInput::Bound(bound) => expect_eq!(bound.snapshot_id(), snapshot),
				OptimizerInput::Region { bound, .. } => expect_eq!(bound.instructions().len(), 1),
				OptimizerInput::VerifiedStructured(_) => {
					return Err(quest_compile::Error::InvalidId.into());
				}
			}
		}
	}
	Ok(())
}

#[gtest]
fn stale_angle_targets_cannot_cancel_two_positive_rotations() -> Result<()> {
	use quest_compile::{Angle, Error};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	for numerator in [1, -1] {
		builder.gate(
			Gate::Rz(Angle::pi(numerator, 2)?),
			&[builder.qubit(0)?],
			&[],
		)?;
	}
	let source = builder.finish()?.bind(&[])?;
	let mut instructions = source.instructions().to_vec();
	let operation = instructions
		.first()
		.ok_or(Error::InvalidId)?
		.operation()
		.clone();
	instructions.last_mut().ok_or(Error::InvalidId)?.operation = operation;
	let input = source.clone().replace_compiled(
		instructions,
		source.dependencies().to_vec(),
		std::sync::Arc::clone(source.provenance_arc()),
	)?;
	let snapshot = input.snapshot_id();
	let result =
		Optimizer::from_bound(input, options(1)?)?.search(BeamOptions::new(1, 1, 1, 1)?)?;
	expect_eq!(result.claim().kind(), PassClaim::Unchanged);
	expect_eq!(
		result.snapshot_id(),
		quest_compile::OptimizerSnapshot::Bound(snapshot)
	);
	Ok(())
}

#[gtest]
fn bound_parity_reserves_a_shared_matrix_once_across_replay_and_search() -> Result<()> {
	use quest_compile::{Error, LinearOptions, MatrixPolicy, NumericalOperator, ParityOptions};
	let mut builder = QuantumRegionBuilder::new(7, 0)?;
	let wires = (0..7)
		.map(|i| builder.qubit(i))
		.collect::<quest_compile::Result<Vec<_>>>()?;
	let matrix = NumericalOperator::from_view(
		faer::Mat::from_fn(128, 128, |r, c| {
			num_complex::Complex64::from(f64::from(r == c))
		}),
		MatrixPolicy::default(),
	)?;
	let bytes = matrix.bytes();
	builder.numerical(matrix, &wires, &[])?;
	for _ in 0..2 {
		builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	}
	let source = builder.finish()?;
	let bound = source.clone().bind(&[])?;
	let run = |max_bytes| {
		source.parity_bound_candidate_from(
			&bound,
			0,
			ParityOptions {
				linear: LinearOptions {
					max_bytes,
					..LinearOptions::default()
				},
				..ParityOptions::default()
			},
			3,
		)
	};
	expect_true!(matches!(
		run(bytes.saturating_sub(1)),
		Err(Error::Budget(_))
	));
	let outcome = Optimizer::from_region(source.clone(), &[], options(7)?)?
		.search(BeamOptions::new(1, 1, 5, 1)?)?;
	expect_eq!(
		outcome
			.search_report()
			.ok_or(Error::InvalidId)?
			.generator_budget_exhaustions(),
		0
	);
	let (candidate, report) = run(bytes.saturating_add(160 * 1024))?;
	expect_eq!(report.claim().kind(), PassClaim::ExactReplayed);
	expect_eq!(candidate.instructions().len(), 1);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn equivalent_operations_with_distinct_checked_histories_remain_distinguishable() -> Result<()> {
	use quest_compile::{Error, StopReason};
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
	let snapshot = program.snapshot_id();
	let (path, client) = worker_script(
		"#!/bin/sh\ninput=$(cat)\nseed=$(printf '%s' \"$input\" | sed -n 's/.*\"seed\":\\([0-9]*\\).*/\\1/p')\nprintf '{\"version\":3,\"seed\":%s,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[]},\"engine\":\"history-fixture\",\"precision_bits\":256}}}' \"$seed\"\n",
	)?;
	let optimizer = Optimizer::from_region(program, &[], options(1)?)?;
	let ledger = optimizer.ledger().clone();
	let result = optimizer.search_with_workers(
		BeamOptions::new(2, 2, 128, 2)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let report = outcome.search_report().ok_or(Error::InvalidId)?;
	expect_eq!(report.worker_requests(), 2);
	// Fallback after worker exhaustion still runs local generators in round 1.
	expect_eq!(outcome.stop_reason(), StopReason::WorkerLimit);
	// Round 0 admits exact (5 ops), parity, bound parity, ZX (3 ops), and ExactMitm (3 ops).
	// Round 1 (width 2) expands both 3-op candidates (distinct checked histories)
	// and derives two distinguishable 1-op barrier snapshots (+2, not +1).
	expect_eq!(report.admitted(), 7);
	// Strict comparison retains the first winning tied candidate (ZX, seed 0).
	let [cert] = report.exact_regions() else {
		return fail!("expected one retained exact region certificate");
	};
	expect_eq!(cert.seed, 0);
	expect_eq!(outcome.claim().kind(), PassClaim::ExactAlgebra);
	// Proof leases stay live until the outcome is dropped.
	expect_ge!(
		ledger.usage().retained_bytes,
		u64::try_from(quest_math::Limits::default().bytes)?,
	);
	let OptimizerInput::Region { source, bound } = outcome.into_input() else {
		return fail!("expected ideal region output");
	};
	expect_eq!(source.snapshot_id(), snapshot);
	expect_eq!(bound.instructions().len(), 1);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn worker_search_retains_proof_leases_until_outcome_drops() -> Result<()> {
	let (path, client) = worker_script(
		"#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"version\":3,\"seed\":0,\"outcome\":{\"Candidate\":{\"sequence\":{\"qubits\":1,\"operations\":[{\"gate\":\"Z\",\"targets\":[0],\"controls\":[]}]},\"engine\":\"lease-fixture\",\"precision_bits\":256}}}'\n",
	)?;
	let optimizer = Optimizer::from_region(worker_input()?, &[], options(1)?)?;
	let ledger = optimizer.ledger().clone();
	let result = optimizer.search_with_workers(
		BeamOptions::new(1, 1, 16, 1)?,
		&client,
		0,
		quest_math::Limits::default(),
	);
	let _ = std::fs::remove_file(path);
	let outcome = result?;
	let live = ledger.usage().retained_bytes;
	expect_ge!(live, u64::try_from(quest_math::Limits::default().bytes)?);
	expect_eq!(live, outcome.budget().retained_bytes);
	drop(outcome);
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}
