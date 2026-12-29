use super::*;
use crate::{ArtifactError, Gate, QuantumRegionBuilder, Routine, Unitary};
use quest_language::semantic::builder::imports::GateImports as _;

fn fixed(repeats: usize) -> Result<String> {
	let limits = ArtifactLimits::default();
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	child.gate(Gate::S, &[child.qubit(0)?], &[])?;
	let leaf = Routine::<Unitary>::from_region(&child.finish()?, limits.compile)?;
	// Keep a modified handle even at count one. The select shares a leaf.
	let shared = leaf
		.select(&leaf.adjoint(), limits.compile)?
		.adjoint()
		.repeat(repeats)?;
	let mut caller = ProgramBuilder::new()?;
	let wires = [caller.qubit("q", 1)?, caller.qubit("selector", 1)?];
	let imported = caller.import_gate("child", shared)?;
	caller.call_gate(&imported, &[], &wires, &[])?;
	let (source, _) = caller.into_invocation(limits.compile)?;
	let (path, dispatch) = prepare(&source)?;
	Ok(Export::new(&source, &path, &dispatch).save(limits, 8)?)
}

fn observations(encoded: &str) -> Result<(usize, usize, usize)> {
	let limits = ArtifactLimits::default();
	let loaded = load(encoded, limits, 8)?;
	let publisher = loaded.publishers.first().or_fail()?;
	let number = serde_json::to_string(publisher)?;
	let size = encoded.len().checked_sub(number.len()).or_fail()?;
	Ok((
		size,
		loaded.dispatch.gates().count(),
		loaded.dispatch.retained_bytes(),
	))
}

fn generated(n: usize, cut: usize, expected: (usize, usize, usize)) -> Result<()> {
	let encoded = fixed(n)?;
	verify_eq!(observations(&encoded)?, expected)?;
	let damaged = mutate(&encoded, |payload| {
		let text = payload["program"].as_str().or_fail()?;
		let at = cut.checked_rem(text.len()).or_fail()?;
		payload["program"] = text.get(..at).or_fail()?.into();
		Ok(())
	})?;
	verify_true!(load(&damaged, ArtifactLimits::default(), 8).is_err())
}

#[gtest]
fn shared_fixed_repetitions_keep_constant_storage_and_reject_truncation() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let expected = observations(&fixed(1)?)?;
	generated(1_000_000, 123, expected)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 12,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(1usize..=1_000_000, any::<usize>()), |(n, cut)| {
		generated(n, cut, expected).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn versions_integrity_and_semantic_failures_have_separate_checks() -> Result<()> {
	let limits = ArtifactLimits::default();
	for version in [1, 7, 9] {
		let old = serde_json::json!({"version":version,"old":{}}).to_string();
		let error = load(&old, limits, 8).err().or_fail()?;
		verify_true!(
			matches!(error,ArtifactError::Incompatible{found,needed:8} if found==version)
		)?;
		verify_true!(error.to_string().contains("rebuild"))?;
	}
	let encoded = fixed(7)?;
	let wrong = encoded.replacen("full-phase", "ignored-phase", 1);
	verify_true!(matches!(
		load(&wrong, limits, 8),
		Err(ArtifactError::IncompatibleConventions)
	))?;
	let tampered = encoded.replacen("program", "programs", 1);
	verify_true!(matches!(
		load(&tampered, limits, 8),
		Err(ArtifactError::Integrity)
	))?;
	for key in ["limits", "records"] {
		let injected = mutate(&encoded, |payload| {
			payload[key]["target"] = true.into();
			Ok(())
		})?;
		expect_true!(matches!(
			load(&injected, limits, 8),
			Err(ArtifactError::Invalid(_))
		));
	}
	let trailing = mutate(&encoded, |payload| {
		let data = payload["program"].as_str().or_fail()?;
		payload["program"] = format!("{data}00").into();
		Ok(())
	})?;
	verify_true!(matches!(
		load(&trailing, limits, 8),
		Err(ArtifactError::Invalid(_))
	))?;
	let tiny = ArtifactLimits { bytes: 1, ..limits };
	verify_true!(matches!(
		load(&trailing, tiny, 8),
		Err(ArtifactError::Budget)
	))?;
	load(&encoded, limits, 8)?;
	Ok(())
}
