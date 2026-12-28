use super::*;
use crate::{
	Numerical, NumericalOperator,
	quantum::RetainedStorage,
	semantic::{ErrorKind, stored::tests::minimum},
};

#[gtest]
fn a_shared_matrix_has_one_admission_per_distinct_edition_even_when_unused() -> Result<()> {
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	child.numerical(
		NumericalOperator::from_fn(2, policy, |r, c| f64::from(r != c).into())?,
		&[child.qubit(0)?],
		&[],
	)?;
	let handle = Routine::<Numerical>::from_region(&child.finish()?, -0.0, policy, limits)?;
	let (source, files) = template("routine unused[1] = capture_0;")?;
	let input = source.invoke(
		&Captures::default(),
		&[Argument::routine(0, handle)],
		&files,
	)?;
	let original = input.verified();
	let distinct = original
		.program()
		.clone()
		.verify_with_captures(original.captures().clone(), limits)?;
	for (edition, work) in [(original, 128usize), (&distinct, 256usize)] {
		let (data, _) = encode(&input, edition, limits)?;
		let read = |max_bytes, work| load(&data, limits, MatrixPolicy { max_bytes }, work);
		for (max, w) in [(255, work), (256, work.checked_sub(1).or_fail()?)] {
			verify_eq!(read(max, w).err().or_fail()?.kind, ErrorKind::Resource)?;
		}
		let (source, current, _) = read(256, work)?.into_parts();
		let id = *source.declarations().first().or_fail()?;
		let h = source.routine::<Numerical>(id)?;
		let history = h.finite_history().or_fail()?;
		let site = history.schedule().next().or_fail()?;
		history.provenance(site).or_fail()?;
		let (matrix, admission) = h.finite_matrix(site).or_fail()?;
		verify_eq!(admission.tolerance.to_bits(), (-0.0f64).to_bits())?;
		let crate::QuantumPayload::Matrix {
			matrix: current, ..
		} = current.captures().quantum.values().next().or_fail()?
		else {
			return fail!("lost matrix");
		};
		verify_eq!(matrix.storage(), current.storage())?;
		verify_eq!(source.finite_certificates().count(), 1)?;
	}
	Ok(())
}

fn boundary(repeat: usize, prune: bool, cut: usize) -> Result<()> {
	let limits = CompileLimits::default();
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	child.global_phase(Angle::pi(1, 4)?, &[])?;
	let handle = Routine::<Unitary>::from_region(&child.finish()?, limits)?.repeat(repeat)?;
	let original = checked(
		"gate unused a { } routine root[1] = capture_0; qubit a; root a;",
		vec![handle],
	)?;
	let current = if prune {
		original.verified().prune(&[], limits)?
	} else {
		original.verified().clone()
	};
	let write = |l| encode(&original, &current, l);
	let nodes = minimum(limits.nodes, |nodes| {
		write(CompileLimits { nodes, ..limits })
	})?;
	let storage_bytes = minimum(limits.storage_bytes, |storage_bytes| {
		write(CompileLimits {
			storage_bytes,
			..limits
		})
	})?;
	let (mut bytes, remaining) = write(CompileLimits {
		nodes,
		storage_bytes,
		..limits
	})?;
	verify_eq!(
		remaining.storage_bytes.checked_add(bytes.capacity()),
		Some(storage_bytes)
	)?;
	let read = |l| load(&bytes, l, MatrixPolicy::default(), 0);
	let nodes = minimum(limits.nodes, |nodes| {
		read(CompileLimits { nodes, ..limits })
	})?;
	let storage_bytes = minimum(limits.storage_bytes, |storage_bytes| {
		read(CompileLimits {
			storage_bytes,
			..limits
		})
	})?;
	let (checked, current, balance) = read(CompileLimits {
		nodes,
		storage_bytes,
		..limits
	})?
	.into_parts();
	let mut ledger = RetainedStorage::for_publication();
	let caller = checked.retained_bytes_with(&mut ledger, limits)?;
	let execution = ledger.execution(&current)?;
	verify_eq!(execution > 0, prune)?;
	verify_eq!(
		storage_bytes
			.checked_sub(bytes.len())
			.and_then(|n| n.checked_sub(caller))
			.and_then(|n| n.checked_sub(execution)),
		Some(balance.storage_bytes)
	)?;
	verify_eq!(
		CompileLimits {
			nodes: limits.nodes,
			storage_bytes: limits.storage_bytes,
			..balance
		},
		limits
	)?;
	let length = cut.checked_rem(bytes.len()).or_fail()?;
	let read = |s: &[u8]| load(s, limits, MatrixPolicy::default(), 0);
	verify_true!(read(bytes.get(..length).or_fail()?).is_err())?;
	bytes.push(0);
	verify_eq!(read(&bytes).err().or_fail()?.kind, ErrorKind::InvalidIr)
}

#[gtest]
fn generated_repeats_editions_and_truncations_obey_both_allowances() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 8,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(0usize..=1_000_000, any::<bool>(), any::<usize>()),
		|(n, prune, cut)| boundary(n, prune, cut).map_err(|e| TestCaseError::fail(e.to_string())),
	)?;
	Ok(())
}
