use googletest::prelude::*;
#[cfg(feature = "macros")]
use quest_compile::circuit;
use quest_compile::{Angle, ArtifactLimits, Constructed, Executable, Program, ProgramBuilder};
#[gtest]
fn source_and_compiled_exports_remain_distinct_and_load_retains_optimized_ssa() -> Result<()> {
	let source = Program::<Constructed>::parse("qubit q;h q;h q;", "artifact.qasm")?.verify()?;
	let optimized = source
		.optimize_quantum(quest_compile::StructuredQuantumOptions::default())?
		.0
		.compile()?;
	let source_text = optimized.export_source(quest_compile::qasm::ExportLimits::default())?;
	expect_eq!(
		optimized
			.syntax()
			.statements
			.iter()
			.filter(|s| matches!(
				s.kind,
				quest_compile::language::syntax::StatementKind::Gate { .. }
			))
			.count(),
		2
	);
	let encoded = optimized.export_compiled(ArtifactLimits::default())?;
	let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	expect_eq!(
		loaded
			.ssa()
			.blocks()
			.iter()
			.flat_map(|b| &b.instructions)
			.filter(|i| matches!(
				i.kind,
				quest_compile::language::ssa::InstructionKind::Gate { .. }
			))
			.count(),
		0
	);
	expect_eq!(
		loaded.export_source(quest_compile::qasm::ExportLimits::default())?,
		source_text
	);
	Ok(())
}
#[cfg(feature = "macros")]
#[gtest]
fn macro_and_builder_exact_captures_roundtrip() -> Result<()> {
	let macro_program = circuit! {qubit q;rz(${Angle::pi(1,4)?}) q;}?.compile()?;
	let mut builder = ProgramBuilder::new()?;
	let q = builder.qubit("q", 1)?;
	let theta = builder.angle(Angle::pi(1, 4)?)?;
	builder.gate(quest_compile::language::GateKind::Rz, &[theta], &[q])?;
	for program in [macro_program, builder.finish()?.compile()?] {
		let encoded = program.export_compiled(ArtifactLimits::default())?;
		let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
		expect_eq!(loaded.exact_captures().len(), 1);
		expect_eq!(loaded.captures(), program.captures());
		expect_true!(
			loaded
				.export_source(quest_compile::qasm::ExportLimits::default())
				.is_err()
		);
	}
	Ok(())
}

#[gtest]
fn old_version_is_reported_even_if_the_envelope_layout_changed() {
	let old = r#"{"version":5,"old_payload":{}}"#;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(old, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Incompatible { found: 5, .. })
	));
}

#[gtest]
fn artifact_conventions_preserve_full_phase_without_repeating_versions() -> Result<()> {
	let program = Program::<Constructed>::parse("qubit q; h q;", "conventions.qasm")?
		.verify()?
		.compile()?;
	let encoded = program.export_compiled(ArtifactLimits::default())?;
	let envelope: serde_json::Value = serde_json::from_str(&encoded)?;
	expect_eq!(
		envelope["conventions"].as_str(),
		Some(
			"quest-ssa;target0-lsb;full-phase;signed-controls;binary64-captures;exact-affine-distinct;portable"
		)
	);
	let corrupted = encoded.replacen("full-phase", "ignore-phase", 1);
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&corrupted, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::IncompatibleConventions)
	));
	Ok(())
}

#[expect(
	clippy::indexing_slicing,
	reason = "The fixture deliberately mutates known JSON envelope fields"
)]
#[expect(
	clippy::format_collect,
	reason = "The fixture recomputes the published hexadecimal digest"
)]
fn mutate_artifact(encoded: &str, change: impl FnOnce(&mut serde_json::Value)) -> Result<String> {
	use sha2::{Digest, Sha256};
	let mut envelope: serde_json::Value = serde_json::from_str(encoded)?;
	let mut publication: serde_json::Value = serde_json::from_str(
		envelope["payload"]
			.as_str()
			.ok_or_else(|| std::io::Error::other("payload"))?,
	)?;
	change(&mut publication);
	let payload = serde_json::to_string(&publication)?;
	let digest: String = Sha256::digest(payload.as_bytes())
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect();
	envelope["payload"] = payload.into();
	envelope["digest"] = digest.into();
	Ok(serde_json::to_string(&envelope)?)
}
#[cfg(feature = "macros")]
#[gtest]
fn artifact_load_rechecks_ir_and_capture_evidence_even_with_valid_digest() -> Result<()> {
	let program = circuit! {qubit q;rz(${Angle::pi(1,4)?}) q;}?.compile()?;
	let encoded = program.export_compiled(ArtifactLimits::default())?;
	let dropped = mutate_artifact(&encoded, |p| {
		p["program"]["blocks"][0]["linear_outputs"] = serde_json::json!([]);
	})?;
	expect_true!(
		Program::<Executable>::load_compiled(&dropped, ArtifactLimits::default()).is_err()
	);
	let broken = mutate_artifact(&encoded, |p| p["program"]["blocks"] = serde_json::json!([]))?;
	expect_true!(Program::<Executable>::load_compiled(&broken, ArtifactLimits::default()).is_err());
	let changed = mutate_artifact(&encoded, |p| {
		p["exact"]["0"]["Affine"]["pi_numerator"] = "2".into();
	})?;
	expect_true!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()).is_err()
	);
	let mut envelope: serde_json::Value = serde_json::from_str(&encoded)?;
	envelope["digest"] = "00".into();
	expect_true!(
		Program::<Executable>::load_compiled(
			&serde_json::to_string(&envelope)?,
			ArtifactLimits::default()
		)
		.is_err()
	);
	Ok(())
}
#[gtest]
fn loaded_scalar_channels_need_the_retained_matrices_and_one_padded_gram_buffer() -> Result<()> {
	use quest_compile::{ArtifactError, MatrixPolicy, NumericalOperator};
	let policy = MatrixPolicy::default();
	let mut builder = ProgramBuilder::new()?;
	builder.qubit("q", 1)?;
	let scalar = NumericalOperator::from_fn(1, policy, |_, _| num_complex::Complex64::ONE)?;
	builder.channel(vec![scalar.clone()], &[], -0.0, policy)?;
	builder.channel(vec![scalar], &[], -0.0, policy)?;
	let saved = builder
		.finish()?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	// Each stored entry reconstructs a separate padded matrix. The last
	// completeness check also needs one live 64-byte Gram buffer.
	let load = |matrix_bytes| {
		Program::<Executable>::load_compiled(
			&saved,
			ArtifactLimits {
				matrix_bytes,
				..ArtifactLimits::default()
			},
		)
	};
	expect_true!(matches!(load(191), Err(ArtifactError::Budget)));
	let loaded = load(192)?;
	expect_eq!(loaded.quantum_payloads().len(), 2);
	for payload in loaded.quantum_payloads().values() {
		let quest_compile::QuantumPayload::Channel(channel) = payload else {
			return fail!("expected a scalar channel");
		};
		expect_eq!(channel.tolerance().to_bits(), (-0.0_f64).to_bits());
	}
	Ok(())
}

#[gtest]
fn loaded_channel_uses_the_supplied_tolerance_for_every_readmission() -> Result<()> {
	use quest_compile::{MatrixPolicy, NumericalOperator, QuantumRegionBuilder};
	let policy = MatrixPolicy::default();
	let limits = ArtifactLimits::default();
	let near = NumericalOperator::from_fn(2, policy, |r, c| {
		num_complex::Complex64::from(if r == c { 0.99 } else { 0.0 })
	})?;
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	finite.channel(vec![near.clone()], &[finite.qubit(0)?], 0.1)?;
	let finite = finite.finish()?;
	let mut embedded = ProgramBuilder::new()?;
	let q = embedded.qubit("q", 1)?;
	embedded.region(finite.clone().bind(&[])?, &[q], &[])?;
	let mut structured = ProgramBuilder::new()?;
	let q = structured.qubit("q", 1)?;
	expect_true!(
		structured
			.channel(vec![near.clone()], std::slice::from_ref(&q), 0.01, policy)
			.is_err()
	);
	structured.channel(vec![near], &[q], 0.1, policy)?;
	for program in [
		Program::<Constructed>::from_region(finite, &[])?.compile()?,
		embedded.finish()?.compile()?,
		structured.finish()?.compile()?,
	] {
		let encoded = program.export_compiled(limits)?;
		let loaded = Program::<Executable>::load_compiled(&encoded, limits)?;
		for executable in [&program, &loaded] {
			expect_eq!(executable.quantum_payloads().len(), 1);
			let Some(quest_compile::QuantumPayload::Channel(channel)) =
				executable.quantum_payloads().get(&0)
			else {
				return fail!("expected one checked channel");
			};
			expect_eq!(channel.tolerance().to_bits(), 0.1_f64.to_bits());
		}
		let saved = loaded.export_compiled(limits)?;
		// Changing one diagonal raises the residual from ~0.028 to ~0.062,
		// still within the original 0.1 allowance. A zero diagonal exceeds it.
		for (value, accepted) in [(0.97_f64, true), (0.0, false), (f64::NAN, false)] {
			let changed = mutate_artifact(&saved, |p| {
				p["payloads"]["0"]["Channel"]["kraus"][0]["entries"][0][0] = value.to_bits().into();
			})?;
			expect_eq!(
				Program::<Executable>::load_compiled(&changed, limits).is_ok(),
				accepted
			);
		}
		for tolerance in [0.01_f64, -1.0, f64::INFINITY, f64::NAN] {
			let changed = mutate_artifact(&saved, |p| {
				p["payloads"]["0"]["Channel"]["tolerance"] = tolerance.to_bits().into();
			})?;
			expect_true!(Program::<Executable>::load_compiled(&changed, limits).is_err());
		}
	}
	Ok(())
}

#[gtest]
fn matrix_channel_oracle_and_finite_provenance_roundtrip() -> Result<()> {
	use quest_compile::{BoundGate, Gate, MatrixPolicy, OracleFragment, QuantumRegionBuilder};
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	let q = finite.qubit(0)?;
	let theta = finite.parameter("theta")?;
	finite.gate(Gate::Rz(Angle::parameter(theta)?), &[q], &[])?;
	let p = Program::<Constructed>::from_region(finite.finish()?, &[(theta, 0.25)])?.compile()?;
	let loaded = Program::<Executable>::load_compiled(
		&p.export_compiled(ArtifactLimits::default())?,
		ArtifactLimits::default(),
	)?;
	expect_eq!(loaded.artifact_sources().len(), 1);
	expect_eq!(loaded.artifact_sources()[0].bindings.len(), 1);
	expect_eq!(loaded.publication_history(), &[p.ssa().snapshot()]);
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	body.gate(Gate::H, &[body.qubit(0)?], &[])?;
	let oracle =
		OracleFragment::from_program(body.finish()?.bind(&[])?, 1e-10, MatrixPolicy::default())?;
	let mut b = ProgramBuilder::new()?;
	let q = b.qubit("q", 1)?;
	let matrix = BoundGate::X.matrix(MatrixPolicy::default())?;
	b.matrix(matrix.clone(), std::slice::from_ref(&q), &[])?;
	b.channel(
		vec![matrix],
		std::slice::from_ref(&q),
		1e-10,
		MatrixPolicy::default(),
	)?;
	let oracle = b.oracle("oracle", oracle)?;
	b.call_gate(&oracle, &[], &[q], &[])?;
	let p = b.finish()?.compile()?;
	let loaded = Program::<Executable>::load_compiled(
		&p.export_compiled(ArtifactLimits::default())?,
		ArtifactLimits::default(),
	)?;
	expect_eq!(loaded.quantum_payloads().len(), 2);
	expect_eq!(loaded.oracle_captures().len(), 1);
	Ok(())
}

#[cfg(all(feature = "macros", feature = "synthesis"))]
#[gtest]
fn synthesis_artifact_retains_and_rechecks_certificate_evidence() -> Result<()> {
	let program = circuit! {qubit q;rz(${Angle::pi(0,1)?}) q;}?.verify()?;
	let original = program.ssa().snapshot();
	let (compiled, report) = program.synthesize_rotations(
		&quest_compile::NativeSynthesis::default(),
		0.1,
		17,
		quest_compile::certified::Limits::default(),
	)?;
	let executable = compiled.compile()?;
	let encoded = executable.export_compiled(ArtifactLimits::default())?;
	let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	expect_eq!(loaded.compilation_evidence().len(), 1);
	expect_eq!(loaded.compilation_evidence()[0].seed, 17);
	let rotation = report.rotations.first().or_fail()?;
	let quest_compile::EvidenceLocation::Structured {
		block,
		instruction,
		span,
		interface,
		outputs,
		input,
		output,
	} = &loaded.compilation_evidence().first().or_fail()?.location
	else {
		return fail!("missing structured synthesis evidence");
	};
	verify_eq!(
		(*block, *instruction, *span),
		(
			rotation.occurrence.block,
			rotation.occurrence.instruction,
			rotation.occurrence.span
		)
	)?;
	verify_eq!(interface, &rotation.interface)?;
	verify_eq!(outputs, &rotation.outputs)?;
	verify_eq!((*input, *output), (original, executable.ssa().snapshot()))?;

	let previous_evidence = mutate_artifact(&encoded, |p| {
		let certificate = &mut p["evidence"][0];
		expect_true!(certificate.get("version").is_none());
		certificate["version"] = 3.into();
	})?;
	expect_true!(
		Program::<Executable>::load_compiled(&previous_evidence, ArtifactLimits::default())
			.is_err()
	);

	let changed = mutate_artifact(&encoded, |p| {
		p["evidence"][0]["target"] = serde_json::json!({"invalid":true});
	})?;
	expect_true!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()).is_err()
	);
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn finite_synthesis_evidence_survives_normal_import_and_compiled_export() -> Result<()> {
	use quest_compile::{Gate, NativeSynthesis, QuantumRegionBuilder, prelude::*};
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::Rz(Angle::pi(0, 1)?), &[b.qubit(0)?], &[])?;
	let source = b.finish()?;
	let input = source.snapshot_id();
	let (region, report) = source.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_compile::certified::Limits::default(),
	)?;
	expect_eq!(report.rotations.len(), 1);
	expect_eq!(
		report.claim().kind(),
		quest_compile::PassClaim::GlobalCertified
	);
	expect_eq!(
		report.claim().input(),
		quest_compile::OptimizerSnapshot::Region(input)
	);
	expect_eq!(
		report.claim().output(),
		quest_compile::OptimizerSnapshot::Region(region.snapshot_id())
	);
	let program = Program::<Constructed>::from_region(region, &[])?.compile()?;
	let encoded = program.export_compiled(ArtifactLimits::default())?;
	let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	let history = loaded.artifact_sources().first().or_fail()?;
	expect_eq!(history.certificates.len(), 1);
	// Synthesizing the identity leaves no instructions to keep the rewrite reachable.
	expect_true!(history.occurrences.is_empty());
	expect_eq!(history.history.len(), 2);
	expect_true!(
		history
			.history
			.iter()
			.any(|node| node.id == report.rotations[0].provenance)
	);
	expect_true!(loaded.provenance().operator_error_bound().is_none());
	// A deleted input cannot also survive as its original source occurrence.
	let restored = mutate_artifact(&encoded, |p| {
		let source = &mut p["finite_sources"][0];
		let leaf = source["history"]
			.as_array()
			.and_then(|nodes| nodes.iter().find(|node| !node["source"].is_null()));
		source["occurrences"] = serde_json::json!([{
			"owner": source["owner"], "index": 0, "source": null, "targets": [],
			"provenance": leaf.map(|node| &node["id"]),
		}]);
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&restored, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	let changed = mutate_artifact(&encoded, |p| {
		p["finite_sources"][0]["certificates"][0]["target"] = serde_json::json!({"invalid":true});
	})?;
	expect_true!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()).is_err()
	);
	Ok(())
}

#[gtest]
fn artifact_admission_bounds_deserialization_and_aggregate_matrix_reconstruction() -> Result<()> {
	use quest_compile::{ArtifactError, BoundGate, MatrixPolicy};
	let mut b = ProgramBuilder::new()?;
	let q = b.qubit("q", 1)?;
	let m = BoundGate::X.matrix(MatrixPolicy::default())?;
	b.matrix(m.clone(), std::slice::from_ref(&q), &[])?;
	b.matrix(m, std::slice::from_ref(&q), &[])?;
	let p = b.finish()?.compile()?;
	let encoded = p.export_compiled(ArtifactLimits::default())?;
	let mut limits = ArtifactLimits::default();
	limits.compile.storage_bytes = 1;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&encoded, limits),
		Err(ArtifactError::Budget)
	));
	// Each 2x2 payload fits individually; simultaneous DTO/native/admission scratch does not.
	let limits = ArtifactLimits {
		matrix_bytes: 400,
		..ArtifactLimits::default()
	};
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&encoded, limits),
		Err(ArtifactError::Budget)
	));
	expect_true!(matches!(
		p.export_compiled(ArtifactLimits {
			bytes: 1,
			..ArtifactLimits::default()
		}),
		Err(ArtifactError::Budget)
	));
	Ok(())
}

#[cfg(feature = "synthesis")]
#[cfg(feature = "macros")]
#[gtest]
fn historical_local_evidence_never_grants_current_executable_equivalence() -> Result<()> {
	let p = circuit! {qubit q;rz(${Angle::pi(0,1)?}) q;}?.verify()?;
	let (p, _) = p.synthesize_rotations(
		&quest_compile::NativeSynthesis::default(),
		0.1,
		3,
		quest_compile::certified::Limits::default(),
	)?;
	let encoded = p.compile()?.export_compiled(ArtifactLimits::default())?;
	let other = circuit! {qubit q;x q;}?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let envelope: serde_json::Value = serde_json::from_str(&other)?;
	let replacement: serde_json::Value = serde_json::from_str(
		envelope
			.get("payload")
			.and_then(serde_json::Value::as_str)
			.ok_or_else(|| std::io::Error::other("payload"))?,
	)?;
	let changed = mutate_artifact(&encoded, |p| p["program"] = replacement["program"].clone())?;
	let loaded = Program::<Executable>::load_compiled(&changed, ArtifactLimits::default())?;
	expect_eq!(
		loaded.compilation_evidence()[0].scope,
		quest_compile::EvidenceScope::HistoricalLocalCertificate
	);
	expect_true!(
		loaded
			.ssa()
			.blocks()
			.iter()
			.flat_map(|b| &b.instructions)
			.any(|i| matches!(
				i.kind,
				quest_compile::language::ssa::InstructionKind::Gate {
					gate: quest_compile::language::GateKind::X,
					..
				}
			))
	);
	Ok(())
}

#[cfg(feature = "macros")]
#[gtest]
fn artifact_unknown_fields_are_incompatible_even_with_recomputed_digest() -> Result<()> {
	let p = circuit! {qubit q;h q;}?.verify()?.compile()?;
	let encoded = p.export_compiled(ArtifactLimits::default())?;
	let changed = mutate_artifact(&encoded, |p| {
		p["new_evidence_semantics"] = serde_json::json!(true);
	})?;
	expect_true!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()).is_err()
	);
	Ok(())
}

fn sparse_artifact() -> Result<String> {
	use quest_compile::{Gate, QuantumRegionBuilder, prelude::*};

	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(1)?;
	let theta = builder.parameter("theta")?;
	let unused = builder.parameter("unused")?;
	builder.gate(Gate::Id, &[q], &[])?;
	builder.gate(Gate::Rz(Angle::parameter(theta)?), &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::Id, &[q], &[])?;
	let (region, _) = builder.finish()?.optimize_exact()?;
	let program = Program::<Constructed>::from_region(region, &[(theta, 0.25), (unused, 0.5)])?;
	Ok(program
		.compile()?
		.export_compiled(ArtifactLimits::default())?)
}

#[gtest]
fn sparse_history_retains_allocations_after_trailing_deletion_and_reexport() -> Result<()> {
	let mut encoded = sparse_artifact()?;
	for _ in 0..2 {
		let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
		let source = loaded.artifact_sources().first().or_fail()?;
		let indices: Vec<_> = source.occurrences.iter().map(|item| item.index).collect();
		expect_eq!(indices, vec![1, 2]);
		expect_eq!(source.history.len(), 2);
		expect_eq!(source.owner, source.occurrences[0].owner);
		expect_eq!(source.source_count, 4);
		expect_eq!(source.next_occurrence, 4);
		expect_eq!(source.node_count, 6);
		expect_eq!(source.num_qubits, 2);
		expect_eq!(source.parameter_count, 2);
		expect_true!(loaded.finite_origin().is_none());
		expect_eq!(
			loaded.provenance().claim().kind(),
			quest_compile::PortableClaimKind::Unchanged
		);
		encoded = loaded.export_compiled(ArtifactLimits::default())?;
	}
	Ok(())
}

fn rejects_history_changes(encoded: &str, cases: &[(&str, u64)]) -> Result<()> {
	for &(path, value) in cases {
		let changed = mutate_artifact(encoded, |p| {
			if let Some(slot) = p.pointer_mut(&format!("/finite_sources/0{path}")) {
				*slot = value.into();
			}
		})?;
		expect_true!(
			matches!(
				Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()),
				Err(quest_compile::ArtifactError::Invalid(_))
			),
			"changed {path} to {value}"
		);
	}
	Ok(())
}

#[gtest]
fn sparse_history_rejects_foreign_duplicate_and_unallocated_occurrences_or_bindings() -> Result<()>
{
	let encoded = sparse_artifact()?;
	rejects_history_changes(
		&encoded,
		&[
			("/owner", u64::MAX),
			("/ideal_snapshot", 0),
			("/bound_snapshot", 0),
			("/num_qubits", 0),
			("/source_count", 5),
			("/node_count", 3),
			("/occurrences/0/owner", u64::MAX),
			("/occurrences/0/index", 4),
			("/occurrences/0/index", 2),
			("/parameter_count", 3),
			("/bindings/0/0", u64::MAX),
			("/bindings/0/1", 2),
			("/bindings/0/1", 1),
			("/bindings/0/2", f64::INFINITY.to_bits()),
		],
	)
}

#[gtest]
fn provenance_leaves_must_name_original_sources_and_use_their_allocated_nodes() -> Result<()> {
	let encoded = sparse_artifact()?;
	rejects_history_changes(
		&encoded,
		&[
			("/history/0/source/0", u64::MAX),
			("/history/0/source/1", 4),
			("/history/0/source/1", 0),
			("/occurrences/0/index", 0),
		],
	)?;
	// Change both ends of the reference, so membership alone would pass.
	for (field, value) in [("index", 6), ("identity", 0)] {
		let changed = mutate_artifact(&encoded, |p| {
			let source = &mut p["finite_sources"][0];
			for node in source["history"].as_array_mut().into_iter().flatten() {
				node["id"][field] = value.into();
			}
			for item in source["occurrences"].as_array_mut().into_iter().flatten() {
				item["provenance"][field] = value.into();
			}
		})?;
		expect_true!(
			matches!(
				Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()),
				Err(quest_compile::ArtifactError::Invalid(_))
			),
			"changed node {field}"
		);
	}
	Ok(())
}

#[cfg(feature = "synthesis")]
fn synthesized_region_with_surviving_leaf() -> Result<quest_compile::QuantumRegion> {
	use quest_compile::{Gate, NativeSynthesis, QuantumRegionBuilder, prelude::*};

	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::Rz(Angle::pi(1, 2)?), &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let (region, _) = builder.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_compile::certified::Limits::default(),
	)?;
	Ok(region)
}

#[cfg(feature = "synthesis")]
#[gtest]
fn certified_outputs_cannot_claim_an_untouched_source_leaf() -> Result<()> {
	let region = synthesized_region_with_surviving_leaf()?;
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	rejects_history_changes(
		&encoded,
		&[
			("/certificates/0/location/Finite/outputs/0/index", 1),
			("/certificates/0/location/Finite/outputs/1/index", 1),
		],
	)
}

#[cfg(feature = "synthesis")]
#[gtest]
fn certified_replacements_must_keep_their_allocation_order_after_the_first_id() -> Result<()> {
	let region = synthesized_region_with_surviving_leaf()?;
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let changed = mutate_artifact(&encoded, |p| {
		let outputs =
			&mut p["finite_sources"][0]["certificates"][0]["location"]["Finite"]["outputs"];
		if let Some(outputs) = outputs.as_array_mut() {
			outputs.swap(1, 2);
		}
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn every_survivor_of_a_certified_rewrite_must_be_a_recorded_output() -> Result<()> {
	let region = synthesized_region_with_surviving_leaf()?;
	let next = region.provenance().next_occurrence();
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let forged = mutate_artifact(&encoded, |p| {
		let source = &mut p["finite_sources"][0];
		source["next_occurrence"] = usize::MAX.into();
		let root = source["certificates"][0]["location"]["Finite"]["output"].clone();
		for item in source["occurrences"].as_array_mut().into_iter().flatten() {
			if item["provenance"] == root {
				item["index"] = next.into();
				break;
			}
		}
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&forged, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn a_later_unrelated_rewrite_cannot_take_a_certified_output_id() -> Result<()> {
	let region = synthesized_region_with_surviving_leaf()?;
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let changed = mutate_artifact(&encoded, |p| {
		let source = &mut p["finite_sources"][0];
		let id = serde_json::json!({"index": source["node_count"], "identity": u64::MAX - 1});
		source["node_count"] = usize::MAX.into();
		let leaf = source["occurrences"]
			.as_array()
			.and_then(|items| items.iter().find(|item| item["index"] == 1))
			.map(|item| item["provenance"].clone());
		if let Some(history) = source["history"].as_array_mut() {
			history.push(serde_json::json!({"id": id, "source": null, "inputs": [leaf]}));
		}
		for item in source["occurrences"].as_array_mut().into_iter().flatten() {
			if item["index"] == 0 {
				item["provenance"] = id.clone();
			}
		}
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn certified_passes_read_successive_snapshots_before_the_final_publication() -> Result<()> {
	use quest_compile::{Gate, NativeSynthesis, QuantumRegionBuilder, prelude::*};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..3 {
		builder.gate(Gate::Rz(Angle::pi(1, 2)?), &[builder.qubit(0)?], &[])?;
	}
	let (region, _) = builder.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_compile::certified::Limits::default(),
	)?;
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	// Keep the same replacements and valid digest. The first two rotations
	// may share an input while the third belongs to a later pass.
	let with_snapshots = |inputs: [u64; 3]| {
		mutate_artifact(&encoded, |p| {
			let source = &mut p["finite_sources"][0];
			source["ideal_snapshot"] = 4.into();
			for (index, input) in inputs.into_iter().enumerate() {
				source["certificates"][index]["location"]["Finite"]["input"] = input.into();
			}
		})
	};
	Program::<Executable>::load_compiled(&with_snapshots([1, 1, 2])?, ArtifactLimits::default())?;
	for inputs in [[1, 2, 1], [1, 2, 4], [1, 2, 5]] {
		let changed = with_snapshots(inputs)?;
		expect_true!(
			matches!(
				Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()),
				Err(quest_compile::ArtifactError::Invalid(_))
			),
			"accepted inputs {inputs:?}"
		);
	}
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn deleted_replacements_still_require_disjoint_fresh_allocations() -> Result<()> {
	use quest_compile::{Gate, NativeSynthesis, QuantumRegionBuilder, prelude::*};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..2 {
		builder.gate(Gate::Rz(Angle::pi(1, 2)?), &[builder.qubit(0)?], &[])?;
	}
	let (region, _) = builder.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_compile::certified::Limits::default(),
	)?;
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let deleted = mutate_artifact(&encoded, |p| {
		p["finite_sources"][0]["occurrences"] = serde_json::json!([]);
	})?;
	Program::<Executable>::load_compiled(&deleted, ArtifactLimits::default())?;
	// Both certificates consume the same snapshot. No other pass can
	// allocate an occurrence between their fresh outputs.
	let gap = mutate_artifact(&deleted, |p| {
		let source = &mut p["finite_sources"][0];
		source["next_occurrence"] = usize::MAX.into();
		let outputs = &mut source["certificates"][1]["location"]["Finite"]["outputs"];
		for output in outputs.as_array_mut().into_iter().flatten().skip(1) {
			if let Some(index) = output["index"].as_u64() {
				output["index"] = index.saturating_add(1).into();
			}
		}
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&gap, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	// A pass cannot read an occurrence allocated by the same pass,
	// even when its ID and parent provenance agree with the first record.
	let chained = mutate_artifact(&deleted, |p| {
		let source = &mut p["finite_sources"][0];
		let first = source["certificates"][0]["location"]["Finite"].clone();
		let second = &mut source["certificates"][1]["location"]["Finite"];
		second["occurrence"] = first["outputs"][1].clone();
		second["outputs"][0] = first["outputs"][1].clone();
		let root = second["output"].clone();
		if let Some(history) = source["history"].as_array_mut() {
			history.retain(|node| node["source"][1] != 1);
			for node in history.iter_mut().filter(|node| node["id"] == root) {
				node["inputs"][0] = first["output"].clone();
			}
		}
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&chained, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	let changed = mutate_artifact(&deleted, |p| {
		let certs = &mut p["finite_sources"][0]["certificates"];
		let mut reused = certs[0]["location"]["Finite"]["outputs"].clone();
		reused[0] = certs[1]["location"]["Finite"]["occurrence"].clone();
		certs[1]["location"]["Finite"]["outputs"] = reused;
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&changed, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn export_rejects_a_reconstructed_survivor_with_false_certificate_provenance() -> Result<()> {
	use quest_compile::{ArtifactError, QuantumRegion};
	let region = synthesized_region_with_surviving_leaf()?;
	let mut occurrences = region.occurrences().clone();
	let root = occurrences.first().or_fail()?.provenance;
	let h = occurrences
		.iter_mut()
		.find(|item| item.id.index() == 1)
		.or_fail()?;
	verify_ne!(h.provenance, root)?;
	h.provenance = root;
	let rebuilt = QuantumRegion::from_parts(
		region.owner(),
		1,
		0,
		vec![],
		occurrences,
		vec![],
		region.limits(),
		region.provenance_arc().clone(),
	)?;
	let program = Program::<Constructed>::from_region(rebuilt, &[])?.compile()?;
	expect_true!(matches!(
		program.export_compiled(ArtifactLimits::default()),
		Err(ArtifactError::Invalid(_))
	));
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn exact_phase_merge_retains_a_certified_id_with_descendant_provenance() -> Result<()> {
	use quest_compile::{
		Gate, GenerationError, QuantumRegionBuilder, RotationGenerator, prelude::*,
	};
	use quest_math::{ApproxCertificate, Limits, Operation, Sequence, Target};
	// Rz(−π) = iZ. Two scalar eighth turns expose a later exact phase merge.
	struct PhaseAndZ;
	impl RotationGenerator for PhaseAndZ {
		fn synthesize_rotation(
			&self,
			target: &Target,
			epsilon: f64,
			_: u64,
			limits: Limits,
		) -> std::result::Result<ApproxCertificate, GenerationError> {
			use quest_math::Gate::{W, Z};
			let candidate = Sequence {
				qubits: 1,
				operations: [W, W, Z]
					.into_iter()
					.map(|gate| Operation {
						gate,
						targets: if gate == W { vec![] } else { vec![0] },
						controls: vec![],
					})
					.collect(),
			};
			Ok(quest_math::certify_rotation(
				&candidate,
				target,
				epsilon.to_bits(),
				limits,
			)?)
		}
	}
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let first = builder.gate(Gate::Rz(Angle::pi(-1, 1)?), &[builder.qubit(0)?], &[])?;
	let (synthesized, report) =
		builder
			.finish()?
			.synthesize_rotations(&PhaseAndZ, 0.1, 1, Limits::default())?;
	let (merged, _) = synthesized.optimize_exact()?;
	verify_eq!(merged.occurrences().len(), 2)?;
	let phase = merged.occurrences().first().or_fail()?;
	verify_eq!(phase.id, first)?;
	verify_ne!(phase.provenance, report.rotations[0].provenance)?;
	let adjoint = merged.clone().into_unitary()?.adjoint()?.into_program();
	for region in [merged, adjoint] {
		let encoded = Program::<Constructed>::from_region(region, &[])?
			.compile()?
			.export_compiled(ArtifactLimits::default())?;
		let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
		let source = loaded.artifact_sources().first().or_fail()?;
		expect_eq!(source.occurrences.len(), 2);
		expect_eq!(source.certificates.len(), 1);
		expect_eq!(source.next_occurrence, 3);
	}
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn certificate_identities_must_belong_to_the_finite_history() -> Result<()> {
	use quest_compile::{
		Control, ControlState, Gate, NativeSynthesis, QuantumRegionBuilder, prelude::*,
	};

	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	builder.gate(
		Gate::Rz(Angle::pi(1, 2)?),
		&[builder.qubit(1)?],
		&[Control::new(builder.qubit(0)?, ControlState::Zero)],
	)?;
	let (region, _) = builder.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_compile::certified::Limits::default(),
	)?;
	let encoded = Program::<Constructed>::from_region(region, &[])?
		.compile()?
		.export_compiled(ArtifactLimits::default())?;
	let loaded = Program::<Executable>::load_compiled(&encoded, ArtifactLimits::default())?;
	let source = loaded.artifact_sources().first().or_fail()?;
	expect_gt!(source.next_occurrence, source.source_count);
	let limit = u64::try_from(source.next_occurrence)?;
	rejects_history_changes(
		&encoded,
		&[
			("/certificates/0/location/Finite/occurrence/owner", u64::MAX),
			("/certificates/0/location/Finite/occurrence/index", limit),
			("/certificates/0/location/Finite/targets/0/owner", u64::MAX),
			("/certificates/0/location/Finite/targets/0/index", 2),
			(
				"/certificates/0/location/Finite/controls/0/qubit/owner",
				u64::MAX,
			),
			("/certificates/0/location/Finite/controls/0/qubit/index", 2),
			("/certificates/0/location/Finite/controls/0/qubit/index", 1),
			("/certificates/0/location/Finite/outputs/0/owner", u64::MAX),
			("/certificates/0/location/Finite/outputs/0/index", limit),
			("/certificates/0/location/Finite/outputs/1/index", 0),
			("/certificates/0/location/Finite/output/identity", u64::MAX),
			("/certificates/0/location/Finite/output/index", 2),
			("/certificates/0/location/Finite/input", 0),
		],
	)?;
	let moved = mutate_artifact(&encoded, |p| {
		p["evidence"] = p["finite_sources"][0]["certificates"].clone();
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&moved, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	Ok(())
}

#[gtest]
fn sparse_history_rejects_unreferenced_nodes_and_excess_register_width() -> Result<()> {
	let encoded = sparse_artifact()?;
	let orphan = mutate_artifact(&encoded, |p| {
		if let Some(items) = p["finite_sources"][0]["occurrences"].as_array_mut() {
			items.pop();
		}
	})?;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&orphan, ArtifactLimits::default()),
		Err(quest_compile::ArtifactError::Invalid(_))
	));
	let wide = mutate_artifact(&encoded, |p| {
		p["finite_sources"][0]["num_qubits"] = 3.into();
	})?;
	let mut limits = ArtifactLimits::default();
	limits.compile.qubits = 2;
	expect_true!(matches!(
		Program::<Executable>::load_compiled(&wide, limits),
		Err(quest_compile::ArtifactError::Budget)
	));
	Ok(())
}

#[gtest]
fn version_six_program_requires_rebuild_before_decoding_quantum_places() -> Result<()> {
	let old = r#"{"version":6,"payload":"{}"}"#;
	let error = Program::<Executable>::load_compiled(old, ArtifactLimits::default())
		.err()
		.or_fail()?;
	expect_that!(
		error.to_string(),
		contains_substring("found version 6, need version 7")
	);
	expect_that!(error.to_string(), contains_substring("rebuild from source"));
	Ok(())
}
