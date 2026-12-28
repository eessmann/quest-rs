//! Limits and one-defect records at the saved-definition boundary.
use super::super::super::{Import, link};
use super::{leaf, load, load_at, replace_reference, save, save_at, single_wire};
use crate::{
	Angle, MatrixPolicy, Numerical, NumericalOperator, Routine, Unitary,
	quantum::{Gate, QuantumRegionBuilder, SourceSpan},
	semantic::{CompileLimits, ErrorKind, SemanticError},
	ssa::{Captures, storage::Reader},
};
use googletest::prelude::*;

fn cutoff<T>(
	attempt: impl Fn(CompileLimits) -> std::result::Result<T, SemanticError>,
) -> Result<CompileLimits> {
	let mut exact = CompileLimits::default();
	for storage in [true, false] {
		let limits = |n| {
			if storage {
				CompileLimits {
					storage_bytes: n,
					..exact
				}
			} else {
				CompileLimits { nodes: n, ..exact }
			}
		};
		let mut high = if storage {
			exact.storage_bytes
		} else {
			exact.nodes
		};
		let mut low = 0usize;
		while low < high {
			let mid = low.midpoint(high);
			match attempt(limits(mid)) {
				Err(e) if e.kind == ErrorKind::Resource => low = mid.checked_add(1).or_fail()?,
				Err(e) => return Err(e.into()),
				Ok(_) => high = mid,
			}
		}
		let error = attempt(limits(high.checked_sub(1).or_fail()?))
			.err()
			.or_fail()?;
		verify_eq!(error.kind, ErrorKind::Resource)?;
		exact = limits(high);
	}
	attempt(exact)?;
	Ok(exact)
}

#[gtest]
fn finite_matrix_sharing_counts_each_allocation_and_one_live_gram_buffer() -> Result<()> {
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let create = || NumericalOperator::from_fn(2, policy, |i, j| f64::from(i != j).into());
	for (shared, bytes) in [(true, 256usize), (false, 384)] {
		let mut b = QuantumRegionBuilder::new(1, 0)?;
		let matrix = create()?;
		let q = [b.qubit(0)?];
		b.numerical(matrix.clone(), &q, &[])?;
		b.numerical(if shared { matrix } else { create()? }, &q, &[])?;
		let child = Routine::<Numerical>::from_region(&b.finish()?, 0.0, policy, limits)?;
		let caller = single_wire(&[1])?;
		let linked = link(
			&caller,
			&Captures::default(),
			&[Import::new(caller.routine_id(1), &child)],
			limits,
		)?;
		let write = |limits| save_at(&linked, limits);
		let data = write(cutoff(write)?)?;
		let read = |limits| {
			load_at(Reader::with_matrices(
				&data,
				limits,
				MatrixPolicy { max_bytes: bytes },
				256,
			)?)
		};
		let restored = read(cutoff(read)?)?;
		verify_eq!(restored.verified().reachable_matrices().count(), 2)?;
		for (max_bytes, work) in [(bytes.checked_sub(1).or_fail()?, 256), (bytes, 255)] {
			let result = load_at(Reader::with_matrices(
				&data,
				limits,
				MatrixPolicy { max_bytes },
				work,
			)?);
			verify_eq!(result.err().or_fail()?.kind, ErrorKind::Resource)?;
		}
	}
	Ok(())
}

fn faulty(n: usize, cut: usize) -> Result<()> {
	let limits = CompileLimits::default();
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = b.qubit(0)?;
	let start = b.gate(Gate::X, &[q], &[])?;
	for i in 0..n {
		b.set_source(Some(SourceSpan::new("τ.qasm", i, n)?));
		b.global_phase(Angle::pi(1, 2)?, &[])?;
	}
	let end = b.gate(Gate::H, &[q], &[])?;
	b.depend(start, end)?;
	let region = b.finish()?;
	let owner = region.owner();
	let root = region.occurrence(end).or_fail()?.provenance;
	let child = Routine::<Unitary>::from_region(&region, limits)?;
	let caller = single_wire(&[1])?;
	let linked = link(
		&caller,
		&Captures::default(),
		&[Import::new(caller.routine_id(1), &child)],
		limits,
	)?;
	let bytes = save(&linked)?;
	let last = u64::try_from(end.index())?;
	let original = [owner, last, last, root.identity()];
	for replacement in [
		[0, last, last, root.identity()],
		[owner, 0, last, root.identity()],
		[owner, u64::MAX, last, root.identity()],
		[owner, last, last, u64::MAX],
	] {
		let data = replace_reference(&bytes, &original, &replacement)?;
		verify_eq!(
			load_at(Reader::new(&data, limits)?).err().or_fail()?.kind,
			ErrorKind::InvalidIr
		)?;
	}
	let cycle = replace_reference(&bytes, &[owner, 0, owner, last], &[owner, last, owner, 0])?;
	verify_true!(load(&cycle).is_err())?;
	let short = cut.checked_rem(bytes.len()).or_fail()?;
	verify_true!(load(bytes.get(..short).or_fail()?).is_err())?;
	let mut extra = bytes.clone();
	extra.push(0);
	verify_true!(load(&extra).is_err())?;
	let result = leaf(&load(&bytes)?)?;
	verify_eq!(
		result.finite_history().or_fail()?.schedule().count(),
		n.checked_add(2).or_fail()?
	)
}

#[gtest]
fn one_bad_reference_rejects_the_record_without_consuming_the_original() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(2usize..12, any::<usize>()), |(n, cut)| {
		faulty(n, cut).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn a_verified_table_with_a_different_matrix_key_cannot_reuse_the_old_sites() -> Result<()> {
	use crate::ssa::{CoherentOperation, RoutineBody, storage::Writer};
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..2 {
		let value = NumericalOperator::from_fn(2, policy, |i, j| f64::from(i != j).into())?;
		b.numerical(value, &[b.qubit(0)?], &[])?;
	}
	let child = Routine::<Numerical>::from_region(&b.finish()?, 0.0, policy, limits)?;
	let caller = single_wire(&[1])?;
	let original = link(
		&caller,
		&Captures::default(),
		&[Import::new(caller.routine_id(1), &child)],
		limits,
	)?;
	let verified = original.verified();
	let mut changed = verified.program().clone();
	let mut keys = changed
		.routines
		.iter_mut()
		.filter_map(|row| match &mut row.body {
			RoutineBody::Coherent(body) => Some(&mut body.instructions),
			RoutineBody::ControlFlow { .. } => None,
		})
		.flatten()
		.filter_map(|item| match &mut item.operation {
			CoherentOperation::Matrix { capture, .. } => Some(capture),
			_ => None,
		});
	let first = keys.next().or_fail()?;
	let second = keys.next().or_fail()?;
	verify_ne!(*first, *second)?;
	std::mem::swap(first, second);
	let other = changed.verify_with_captures(verified.captures().clone(), limits)?;
	let mut stream = Writer::buffer(limits, other.retained_bytes())?;
	stream.program(&other)?;
	original.write_histories(&mut stream)?;
	let data = stream.finish();
	verify_eq!(
		load_at(Reader::new(&data, limits)?).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)?;
	load(&save(&original)?)?;
	Ok(())
}
