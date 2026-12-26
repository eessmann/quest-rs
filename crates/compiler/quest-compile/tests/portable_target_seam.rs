//! Spec #104 compiler and non-QuEST seam tests (portable pass algebra,
//! pure-Rust backend execution, portable artifacts, nested conditionals, `MatrixTable`).
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::many_single_char_names
)]
use faer::Mat;
use googletest::{Result, prelude::*};
use num_complex::Complex64;
use quest_compile::dispatch_recipe::{MatrixRecipe, MatrixTable};
use quest_compile::language::{
	ssa::InstructionKind,
	vm::{self, GateRequest, QuantumBackend, RunInputs},
};
use quest_compile::prelude::*;
use quest_compile::{
	Angle, ApproximationMode, ArtifactError, ArtifactLimits, BeamOptions, BudgetLedger,
	Constructed, Control, ControlState, CostProfile, DeploymentKind, DeploymentSnapshot, Error,
	ExactOptions, Gate, GateAction, MatrixPolicy, NativeWeights, NumericalOperator,
	OptimizationLimits, OptimizationTarget, OptimizerSnapshot, PassClaim, PersistedSnapshot,
	PortableClaimKind, Program, QuantumRegionBuilder, RBig, RegionPipeline, RegionStep, Staged,
	StructuredPipeline, StructuredQuantumOptions, StructuredStep, TargetOptimizer, TargetOptions,
};

type C = Complex64;

/// Pure-Rust state-vector backend for independent complex-amplitude verification (ADR 0002).
struct PureRustSv {
	num_qubits: usize,
	state: Vec<C>,
	measurements: Vec<bool>,
	resets: usize,
}

impl PureRustSv {
	fn new(num_qubits: usize) -> Self {
		let mut state = vec![C::new(0.0, 0.0); 1usize << num_qubits];
		state[0] = C::new(1.0, 0.0);
		Self {
			num_qubits,
			state,
			measurements: Vec::new(),
			resets: 0,
		}
	}

	fn apply_1q(&mut self, target: usize, m: [[C; 2]; 2], controls: &[(usize, bool)]) {
		let tmask = 1usize << target;
		let dim = self.state.len();
		for basis in 0..dim {
			if (basis & tmask) != 0 {
				continue;
			}
			if !controls
				.iter()
				.all(|&(c, pos)| ((basis >> c) & 1 == 1) == pos)
			{
				continue;
			}
			let i0 = basis;
			let i1 = basis | tmask;
			let a0 = self.state[i0];
			let a1 = self.state[i1];
			self.state[i0] = m[0][0] * a0 + m[0][1] * a1;
			self.state[i1] = m[1][0] * a0 + m[1][1] * a1;
		}
	}

	fn apply_global_phase(&mut self, radians: f64, controls: &[(usize, bool)]) {
		let phase = C::from_polar(1.0, radians);
		for (basis, amp) in self.state.iter_mut().enumerate() {
			if controls
				.iter()
				.all(|&(c, pos)| ((basis >> c) & 1 == 1) == pos)
			{
				*amp *= phase;
			}
		}
	}
}

fn gate_1q(action: GateAction) -> quest_compile::Result<[[C; 2]; 2]> {
	let z = C::new(0.0, 0.0);
	let o = C::new(1.0, 0.0);
	let i = C::new(0.0, 1.0);
	let inv_s2 = C::new(std::f64::consts::FRAC_1_SQRT_2, 0.0);
	Ok(match action {
		GateAction::Gate(gate) => match gate {
			quest_compile::BoundGate::Id => [[o, z], [z, o]],
			quest_compile::BoundGate::H => [[inv_s2, inv_s2], [inv_s2, -inv_s2]],
			quest_compile::BoundGate::X => [[z, o], [o, z]],
			quest_compile::BoundGate::Y => [[z, -i], [i, z]],
			quest_compile::BoundGate::Z => [[o, z], [z, -o]],
			quest_compile::BoundGate::Rx(a) => {
				let c = C::new((0.5 * a).cos(), 0.0);
				let s = -i * (0.5 * a).sin();
				[[c, s], [s, c]]
			}
			quest_compile::BoundGate::Ry(a) => {
				let c = C::new((0.5 * a).cos(), 0.0);
				let s = C::new((0.5 * a).sin(), 0.0);
				[[c, -s], [s, c]]
			}
			quest_compile::BoundGate::Rz(a) => [
				[C::from_polar(1.0, -0.5 * a), z],
				[z, C::from_polar(1.0, 0.5 * a)],
			],
			quest_compile::BoundGate::Phase(a) => [[o, z], [z, C::from_polar(1.0, a)]],
			_ => return Err(Error::NotUnitary),
		},
		GateAction::GlobalPhase(_) => return Err(Error::NotUnitary),
	})
}

impl QuantumBackend for PureRustSv {
	type Error = Error;

	fn apply_gate(&mut self, request: GateRequest<'_>) -> quest_compile::Result<()> {
		let controls: Vec<(usize, bool)> = request
			.controls
			.iter()
			.map(|c| (c.qubit, c.positive))
			.collect();
		match request.action()? {
			GateAction::GlobalPhase(radians) => {
				self.apply_global_phase(radians, &controls);
			}
			GateAction::Gate(gate) => {
				let [target] = request.targets else {
					return Err(Error::NotUnitary);
				};
				let m = gate_1q(GateAction::Gate(gate))?;
				self.apply_1q(*target, m, &controls);
			}
		}
		Ok(())
	}

	fn measure(&mut self, qubit: usize) -> quest_compile::Result<bool> {
		let mask = 1usize << qubit;
		let p1: f64 = self
			.state
			.iter()
			.enumerate()
			.filter(|(b, _)| (b & mask) != 0)
			.map(|(_, a)| a.norm_sqr())
			.sum();
		let outcome = p1 >= 0.5;
		self.measurements.push(outcome);
		let norm = if outcome {
			p1.sqrt()
		} else {
			(1.0 - p1).sqrt()
		};
		for (b, a) in self.state.iter_mut().enumerate() {
			if ((b & mask) != 0) == outcome && norm > 0.0 {
				*a /= norm;
			} else {
				*a = C::new(0.0, 0.0);
			}
		}
		Ok(outcome)
	}

	fn reset(&mut self, qubit: usize) -> quest_compile::Result<()> {
		let _ = self.num_qubits;
		self.resets += 1;
		if self.measure(qubit)? {
			self.apply_1q(
				qubit,
				[
					[C::new(0.0, 0.0), C::new(1.0, 0.0)],
					[C::new(1.0, 0.0), C::new(0.0, 0.0)],
				],
				&[],
			);
		}
		Ok(())
	}

	fn barrier(&mut self, _qubits: &[usize]) -> quest_compile::Result<()> {
		Ok(())
	}
}

fn sv_deployment(width: usize, distributed: bool) -> quest_compile::Result<DeploymentSnapshot> {
	let nodes = if distributed { 2 } else { 1 };
	let total = 1u64 << width;
	DeploymentSnapshot::new(
		DeploymentKind::StateVector,
		width,
		false,
		distributed,
		false,
		0,
		nodes,
		total / u64::try_from(nodes).unwrap_or(1),
	)
}

fn run_exec(exec: &Program<quest_compile::Executable>) -> Result<PureRustSv> {
	let mut backend = PureRustSv::new(exec.num_qubits());
	vm::Interpreter::new(vm::InterpreterLimits::default()).run_prepared(
		exec.ssa(),
		exec.dispatch(),
		&mut backend,
		&RunInputs::default(),
		exec.captures(),
	)?;
	Ok(backend)
}

#[gtest]
fn controlled_rotation_sweep_portable_rewrite_bind_execute_and_artifact_roundtrip() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q0 = builder.qubit(0)?;
	let q1 = builder.qubit(1)?;
	let theta = builder.parameter("theta")?;
	builder.gate(Gate::H, &[q0], &[])?;
	builder.gate(Gate::H, &[q0], &[])?;
	builder.gate(Gate::X, &[q0], &[])?;
	builder.gate(
		Gate::Rz(Angle::parameter(theta)?),
		&[q1],
		&[Control::new(q0, ControlState::One)],
	)?;
	builder.gate(Gate::H, &[q1], &[])?;
	builder.gate(Gate::H, &[q1], &[])?;
	let original = builder.finish()?;

	// Pre-bind portable pipeline rewrite once.
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let pipeline = RegionPipeline::new().then(RegionStep::Exact(ExactOptions::default()));
	let (staged_opt, pipe_report) = pipeline.run(Staged::new(original.clone()), &ledger)?;
	expect_eq!(pipe_report.claim().kind(), PortableClaimKind::ExactAlgebra);
	expect_eq!(staged_opt.value().schedule().len(), 2);

	// PortableOptimizer outcome exposes read-only ledger with zero retained bytes after drop.
	let portable_outcome = original.clone().optimize_portable()?;
	let opt_ledger = portable_outcome.ledger().clone();
	expect_eq!(
		portable_outcome.claim().kind(),
		PortableClaimKind::ExactAlgebra
	);
	let optimized = portable_outcome.into_value();
	expect_eq!(opt_ledger.usage().retained_bytes, 0);

	// Bind multiple angles and verify exact complex amplitudes directly (no phase alignment).
	for angle in [0.0, 0.25, 0.75, -1.1] {
		let ref_exec = original
			.clone()
			.bind(&[(theta, angle)])?
			.into_executable()?;
		let opt_exec = optimized
			.clone()
			.bind(&[(theta, angle)])?
			.into_executable()?;
		let ref_sv = run_exec(&ref_exec)?;
		let opt_sv = run_exec(&opt_exec)?;
		for (idx, (a, b)) in ref_sv.state.iter().zip(&opt_sv.state).enumerate() {
			expect_lt!((a - b).norm(), 1e-12, "angle {angle} basis {idx}");
		}
	}

	// Artifact round-trip preserves historical claims, mints fresh SnapshotId, rebuilds dispatch.
	let pre_exec = staged_opt
		.bind(&[(theta, 0.4)])?
		.into_verified()?
		.into_executable()?;
	let pre_snapshot = pre_exec.ssa().snapshot();
	let encoded = pre_exec.export_compiled(ArtifactLimits::default())?;
	let loaded =
		Program::<quest_compile::Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	expect_ne!(loaded.ssa().snapshot(), pre_snapshot);
	expect_true!(!loaded.historical_claims().is_empty());
	let expected_sv = run_exec(&pre_exec)?;
	let loaded_sv = run_exec(&loaded)?;
	for (a, b) in expected_sv.state.iter().zip(&loaded_sv.state) {
		expect_lt!((a - b).norm(), 1e-12);
	}

	// Loaded executable feeds into BOTH into_verified().specialize(...) AND optimize_for(&target).
	let specialized = loaded
		.clone()
		.into_verified()
		.specialize(&RunInputs::default())?;
	expect_eq!(specialized.compile()?.num_qubits(), 2);

	let target = OptimizationTarget::once(
		sv_deployment(2, false)?,
		CostProfile::NativeV2(NativeWeights::default()),
	)?;
	let target_program = loaded.optimize_for(&target)?;
	expect_eq!(target_program.num_qubits(), 2);
	expect_eq!(target_program.target().deployment(), target.deployment());
	Ok(())
}

#[gtest]
fn effectful_program_portable_artifact_and_target_optimization() -> Result<()> {
	let source = r#"
		qubit q;
		bit c;
		h q;
		h q;
		x q;
		c = measure q;
		if (int(uint[1](c)) == 1) { reset q; }
		h q;
		h q;
		output bit[1] out = "0";
		out[0] = c;
	"#;
	let verified = Program::<Constructed>::parse(source, "effectful.qasm")?.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let pipeline = StructuredPipeline::new()
		.then(StructuredStep::Quantum(StructuredQuantumOptions::default()));
	let (staged, report) = pipeline.run(Staged::from_verified(verified), &ledger)?;
	expect_eq!(report.claim().kind(), PortableClaimKind::ExactAlgebra);

	let exec = staged.into_executable()?;
	let encoded = exec.export_compiled(ArtifactLimits::default())?;
	let loaded =
		Program::<quest_compile::Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	expect_true!(!loaded.historical_claims().is_empty());

	let sv_before = run_exec(&exec)?;
	let sv_after = run_exec(&loaded)?;
	expect_eq!(sv_before.measurements, sv_after.measurements);
	expect_eq!(sv_before.resets, sv_after.resets);
	for (a, b) in sv_before.state.iter().zip(&sv_after.state) {
		expect_lt!((a - b).norm(), 1e-12);
	}

	let target = OptimizationTarget::once(
		sv_deployment(1, false)?,
		CostProfile::NativeV2(NativeWeights::default()),
	)?;
	let target_program = loaded.optimize_for(&target)?;
	expect_true!(target_program.as_target_plan().ssa.reachable_reset());
	let has_measure = target_program
		.as_target_plan()
		.ssa
		.blocks()
		.iter()
		.flat_map(|b| &b.instructions)
		.any(|i| matches!(i.kind, InstructionKind::Measure { .. }));
	expect_true!(has_measure);
	Ok(())
}

#[gtest]
fn stage_error_returns_last_admitted_stage_by_value() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	let original = builder.finish()?;
	let original_id = original.snapshot_id();

	let tight_ledger = BudgetLedger::new(OptimizationLimits::new(1, 1)?);
	let err = Staged::new(original)
		.apply(
			quest_compile::PortableBeamPass(
				quest_compile::PortableOptions::default(),
				BeamOptions::default(),
			),
			&tight_ledger,
		)
		.unwrap_err();
	let (completed, pass_name, _cause) = err.into_parts();
	expect_eq!(pass_name, "portable_beam");
	expect_eq!(completed.value().snapshot_id(), original_id);
	expect_eq!(completed.claim().kind(), PortableClaimKind::Unchanged);
	Ok(())
}

#[gtest]
fn portable_claim_kind_excludes_numerical_rounding_and_compose_rejects_mismatched_snapshots()
-> Result<()> {
	expect_true!(PortableClaimKind::try_from(PassClaim::NumericalRounding).is_err());

	let mut a = QuantumRegionBuilder::new(1, 0)?;
	let q = a.qubit(0)?;
	a.gate(Gate::H, &[q], &[])?;
	let r1 = a.finish()?;
	let b1 = r1.clone().bind(&[])?;
	let (fused, fusion_report) = b1.clone().fuse(quest_compile::FusionOptions::default())?;

	// Fused/Target snapshots are unrepresentable in persisted artifact claim records.
	expect_true!(
		PersistedSnapshot::try_from(OptimizerSnapshot::Fused(fused.snapshot_id())).is_err()
	);
	expect_true!(PortableClaimKind::try_from(fusion_report.claim().kind()).is_ok());

	// Numerical fusion on 2 gates produces NumericalRounding, which PortableClaimKind rejects.
	let mut two = QuantumRegionBuilder::new(1, 0)?;
	let q2 = two.qubit(0)?;
	two.gate(Gate::H, &[q2], &[])?;
	two.gate(Gate::X, &[q2], &[])?;
	let (_fused2, report2) = two
		.finish()?
		.bind(&[])?
		.fuse(quest_compile::FusionOptions::default())?;
	expect_eq!(report2.claim().kind(), PassClaim::NumericalRounding);
	expect_true!(PortableClaimKind::try_from(report2.claim().kind()).is_err());

	// Non-contiguous claims cannot compose.
	let c1 = *Staged::new(r1).claim();
	let c2 = *Staged::new(b1).claim();
	expect_true!(c1.compose(c2).is_err());

	// ScopedClaim::compose rejects any rewrite step following NumericalRounding.
	let mut two_b = QuantumRegionBuilder::new(1, 0)?;
	let qb = two_b.qubit(0)?;
	two_b.gate(Gate::H, &[qb], &[])?;
	two_b.gate(Gate::X, &[qb], &[])?;
	let (_, round_report) = two_b
		.finish()?
		.bind(&[])?
		.fuse(quest_compile::FusionOptions::default())?;
	let rounded = *round_report.claim();
	expect_eq!(rounded.kind(), PassClaim::NumericalRounding);
	expect_true!(rounded.compose(c2.into_scoped_claim()).is_err());
	Ok(())
}

#[gtest]
fn artifact_and_template_share_one_version_and_reject_other_versions() -> Result<()> {
	let source = Program::<Constructed>::parse("qubit q; h q;", "storage.qasm")?;
	let template = quest_compile::language::semantic::template::encode(source.typed())?;
	let template: serde_json::Value = serde_json::from_str(&template)?;
	let encoded = source
		.verify()?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let mut envelope: serde_json::Value = serde_json::from_str(&encoded)?;
	expect_eq!(envelope["version"], template["version"]);
	let current = template["version"].as_u64().or_fail()?;
	for version in [0, 1, 2, 3, 4, 5, u32::MAX] {
		envelope["version"] = version.into();
		let error = Program::<quest_compile::Executable>::load_compiled(
			&serde_json::to_string(&envelope)?,
			ArtifactLimits::default(),
		)
		.err()
		.or_fail()?;
		expect_true!(matches!(
			error,
			ArtifactError::Incompatible { found, needed } if found == version && u64::from(needed) == current
		));
		let message = error.to_string();
		expect_that!(
			message,
			contains_substring(format!("found version {version}"))
		);
		expect_that!(
			message,
			contains_substring(format!("need version {current}"))
		);
		expect_that!(message, contains_substring("rebuild from source"));
	}
	Ok(())
}

#[gtest]
fn artifact_rejects_tampered_digest_and_target_fused_region() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let exec = builder.finish()?.bind(&[])?.into_executable()?;
	let encoded = exec.export_compiled(ArtifactLimits::default())?;
	let mut tampered: serde_json::Value = serde_json::from_str(&encoded)?;
	tampered["payload"] = serde_json::json!("{}");
	expect_true!(matches!(
		Program::<quest_compile::Executable>::load_compiled(
			&serde_json::to_string(&tampered)?,
			ArtifactLimits::default()
		),
		Err(ArtifactError::Integrity)
	));

	// Craft a digest-valid envelope containing a target-fused region.
	let (payload_str, digest) = tampered_payload_with_terminal_fused(&encoded)?;
	let mut fused_env: serde_json::Value = serde_json::from_str(&encoded)?;
	fused_env["payload"] = serde_json::json!(payload_str);
	fused_env["digest"] = serde_json::json!(digest);
	expect_true!(matches!(
		Program::<quest_compile::Executable>::load_compiled(
			&serde_json::to_string(&fused_env)?,
			ArtifactLimits::default()
		),
		Err(ArtifactError::Invalid(_))
	));
	Ok(())
}

fn tampered_payload_with_terminal_fused(encoded: &str) -> Result<(String, String)> {
	use sha2::Digest;
	use std::fmt::Write;
	let env: serde_json::Value = serde_json::from_str(encoded)?;
	let payload_str = env["payload"].as_str().ok_or(Error::InvalidId)?;
	let mut payload: serde_json::Value = serde_json::from_str(payload_str)?;
	let regions = payload["program"]["regions"]
		.as_array_mut()
		.ok_or(Error::InvalidId)?;
	let first = regions.first_mut().ok_or(Error::InvalidId)?;
	first["terminal_fused"] = serde_json::json!(true);
	let updated = serde_json::to_string(&payload)?;
	let digest =
		sha2::Sha256::digest(updated.as_bytes())
			.iter()
			.fold(String::new(), |mut out, byte| {
				let _ = write!(out, "{byte:02x}");
				out
			});
	Ok((updated, digest))
}

#[gtest]
fn channel_and_conditional_global_approx_rejected_before_allocation() -> Result<()> {
	let mut ch_builder = QuantumRegionBuilder::new(1, 0)?;
	let q = ch_builder.qubit(0)?;
	let kraus = NumericalOperator::from_view(
		Mat::from_fn(2, 2, |r, c| C::from(f64::from(r == c))),
		MatrixPolicy::default(),
	)?;
	ch_builder.channel(vec![kraus], &[q], 1e-12)?;
	let ch_bound = ch_builder.finish()?.bind(&[])?;

	let sv_opts = TargetOptions::default_for(OptimizationTarget::once(
		sv_deployment(1, false)?,
		CostProfile::CliffordTV2,
	)?);
	expect_true!(matches!(
		TargetOptimizer::from_bound(ch_bound.clone(), sv_opts),
		Err(Error::Unsupported("channel requires density deployment"))
	));

	let dm_deployment = DeploymentSnapshot::new(
		DeploymentKind::DensityMatrix,
		1,
		false,
		false,
		false,
		0,
		1,
		4,
	)?;
	let dm_ok = TargetOptions::default_for(OptimizationTarget::once(
		dm_deployment,
		CostProfile::CliffordTV2,
	)?);
	let admitted = TargetOptimizer::from_bound(ch_bound, dm_ok)?;
	let outcome = admitted.search(BeamOptions::new(1, 1, 4, 1)?)?;
	expect_eq!(outcome.instructions().len(), 1);

	let mut cond_builder = QuantumRegionBuilder::new(1, 1)?;
	let q = cond_builder.qubit(0)?;
	let b0 = cond_builder.bit(0)?;
	cond_builder.gate_if(b0, true, Gate::X, &[q], &[])?;
	let cond_bound = cond_builder.finish()?.bind(&[])?;
	let sv_global = TargetOptions::default_for(OptimizationTarget::once(
		sv_deployment(1, false)?,
		CostProfile::CliffordTV2,
	)?)
	.with_approximation(ApproximationMode::global(RBig::from(1))?);
	expect_true!(matches!(
		TargetOptimizer::from_bound(cond_bound, sv_global),
		Err(Error::Unsupported("global approximation composition"))
	));
	Ok(())
}

#[gtest]
fn matrix_table_deduplicates_and_preserves_insertion_order() -> Result<()> {
	let h = NumericalOperator::from_view(
		Mat::from_fn(2, 2, |r, c| {
			let s = std::f64::consts::FRAC_1_SQRT_2;
			C::from(if r == 1 && c == 1 { -s } else { s })
		}),
		MatrixPolicy::default(),
	)?;
	let h_clone = h.clone();
	let x = NumericalOperator::from_view(
		Mat::from_fn(2, 2, |r, c| C::from(f64::from(r != c))),
		MatrixPolicy::default(),
	)?;
	let mut table = MatrixTable::new();
	table.insert_profile(MatrixRecipe::new(&h, &[])?, 10usize)?;
	table.insert_profile(MatrixRecipe::new(&x, &[])?, 20usize)?;
	table.insert_profile(MatrixRecipe::new(&h_clone, &[])?, 30usize)?;
	expect_eq!(table.len(), 2);
	expect_eq!(table.get_profile(MatrixRecipe::new(&h, &[])?), Some(&30));
	expect_eq!(table.get_profile(MatrixRecipe::new(&x, &[])?), Some(&20));
	let values: Vec<_> = table.values().copied().collect();
	expect_eq!(values, vec![30, 20]);
	Ok(())
}
