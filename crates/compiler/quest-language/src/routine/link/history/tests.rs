mod admission;
mod execution;
use super::super::{Import, Lineage, Linked, link};
use crate::{
	Angle, Numerical, Routine, Unitary,
	quantum::{ExpansionLimits, Gate, QuantumRegionBuilder, SourceSpan},
	routine::link_tests::single_wire,
	semantic::CompileLimits,
	ssa::{
		Captures,
		storage::{Reader, Writer},
	},
};
use googletest::prelude::*;
use std::sync::Arc;

fn save(source: &Linked) -> Result<Vec<u8>> {
	Ok(save_at(source, CompileLimits::default())?)
}

fn save_at(source: &Linked, limits: CompileLimits) -> super::Result<Vec<u8>> {
	// #263 supplies the retained walk for the entire pair. Use the table
	// and all imported histories as the live input to this smaller example.
	let mut live = source.verified().retained_bytes();
	for h in source
		.lineage
		.iter()
		.flat_map(|lineage| lineage.histories())
	{
		live = crate::semantic::retained::sum([live, h.retained_bytes()?])?;
	}
	let mut w = Writer::buffer(limits, live)?;
	w.program(source.verified())?;
	source.write_histories(&mut w)?;
	Ok(w.finish())
}

fn load(data: &[u8]) -> Result<Linked> {
	Ok(load_at(Reader::new(data, CompileLimits::default())?)?)
}

fn load_at(mut r: Reader<'_>) -> super::Result<Linked> {
	use crate::ssa::storage::Budget;
	let candidate = r.program()?;
	let pending = super::Pending::read(&mut r)?;
	let mut budget = Budget(r.finish()?);
	budget.reserve(pending.charge())?;
	let verified = candidate.verify(budget.0)?;
	budget.reserve(verified.retained_bytes())?;
	// The test caller has a single local entry. #263 supplies the checked
	// imported closure, verification work balance and source origins here.
	let (histories, _) = pending.bind(&verified, |id| id != verified.program().entry, budget.0)?;
	Ok(Linked {
		verified,
		lineage: Some(Arc::new(Lineage {
			histories,
			..Lineage::default()
		})),
		declarations: Vec::new(),
	})
}

fn leaf(source: &Linked) -> Result<Routine<Numerical>> {
	source
		.verified()
		.program()
		.routines
		.iter()
		.find_map(|row| {
			source
				.routine::<Numerical>(row.id)
				.ok()
				.filter(|r| r.finite_history().is_some())
		})
		.or_fail()
}

#[gtest]
fn nested_finite_sites_keep_their_order_sources_and_leaves_under_fresh_owners() -> Result<()> {
	let limits = CompileLimits::default();
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = b.qubit(0)?;
	let span = SourceSpan::new("α.qasm", 15, 30)?;
	let phase = b.global_phase(Angle::pi(1, 3)?, &[])?;
	b.set_source(Some(span.clone()));
	let x = b.gate(Gate::X, &[q], &[])?;
	b.depend(phase, x)?;
	b.depend(phase, x)?;
	b.barrier(&[q])?;
	let original = Routine::<Unitary>::from_region(&b.finish()?, limits)?;
	let caller = single_wire(&[1])?;
	let imports = [Import::new(caller.routine_id(1), &original)];
	let linked = link(&caller, &Captures::default(), &imports, limits)?;
	let copy = load(&save(&linked)?)?;
	let again = load(&save(&copy)?)?;
	let mut prior = x;
	for owner in [&copy, &again] {
		let restored = leaf(owner)?;
		let history = restored.finite_history().or_fail()?;
		let ids: Vec<_> = history.schedule().collect();
		let [a, b, c] = ids.as_slice() else {
			return fail!("missing finite site");
		};
		expect_eq!((a.index(), b.index(), c.index()), (0, 1, 2));
		expect_eq!(history.source(*a), None);
		expect_eq!(history.source(*b), Some(&span));
		expect_eq!(history.explicit_edges(), &[(*a, *b), (*a, *b)]);
		expect_true!(history.provenance(prior).is_none());
		let (graph, root) = history.provenance(*b).or_fail()?;
		expect_eq!(
			graph.source_leaves(root, ExpansionLimits::default())?,
			vec![*b]
		);
		prior = *b;
	}
	Ok(())
}

#[gtest]
fn phases_leave_matrix_positions_in_the_checked_bank_after_two_links() -> Result<()> {
	use crate::{MatrixPolicy, NumericalOperator};
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let make = || NumericalOperator::from_fn(2, policy, |i, j| f64::from(i != j).into());
	let shared = make()?;
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = [b.qubit(0)?];
	b.global_phase(Angle::pi(1, 2)?, &[])?;
	b.numerical(shared.clone(), &q, &[])?;
	b.global_phase(Angle::pi(-1, 3)?, &[])?;
	b.numerical(shared.admit_unitary(0.0, policy, 28)?, &q, &[])?;
	b.numerical(make()?, &q, &[])?;
	let child = Routine::<Numerical>::from_region(&b.finish()?, -0.0, policy, limits)?;
	let branch = single_wire(&[2])?;
	let bind = || -> Result<_> {
		let linked = link(
			&branch,
			&Captures::default(),
			&[Import::new(branch.routine_id(2), &child)],
			limits,
		)?;
		Ok(linked.routine::<Numerical>(linked.verified().program().entry)?)
	};
	let (left, right) = (bind()?, bind()?);
	let caller = single_wire(&[1, 2])?;
	let linked = link(
		&caller,
		&Captures::default(),
		&[
			Import::new(caller.routine_id(1), &left),
			Import::new(caller.routine_id(2), &right),
		],
		limits,
	)?;
	let copy = load(&save(&linked)?)?;
	for source in [&linked, &copy] {
		expect_eq!(source.verified().reachable_matrices().count(), 3);
		let handle = leaf(source)?;
		let ids: Vec<_> = handle.finite_history().or_fail()?.schedule().collect();
		let [a, first, c, second, third] = ids.as_slice() else {
			return fail!("missing matrix or phase");
		};
		expect_true!(handle.finite_matrix(*a).is_none() && handle.finite_matrix(*c).is_none());
		let (one, checked) = handle.finite_matrix(*first).or_fail()?;
		let (two, _) = handle.finite_matrix(*second).or_fail()?;
		let (three, _) = handle.finite_matrix(*third).or_fail()?;
		expect_eq!(checked.tolerance.to_bits(), (-0.0_f64).to_bits());
		expect_eq!(one.storage(), two.storage());
		expect_ne!(two.storage(), three.storage());
		expect_true!(one.unitary_evidence().is_none());
		expect_true!(two.unitary_evidence().is_some());
	}
	Ok(())
}

#[gtest]
fn deleted_rotations_keep_their_certificates_even_on_an_empty_schedule() -> Result<()> {
	use crate::quantum::{
		QuantumRegion,
		evidence::{CompilationEvidence, EvidenceLocation, EvidenceScope},
	};
	use quest_compile::{NativeSynthesis, RotationGenerator};
	let limits = CompileLimits::default();
	let generator = NativeSynthesis::default();
	for numerator in [0, 2] {
		let mut b = QuantumRegionBuilder::new(1, 0)?;
		let q = b.qubit(0)?;
		let id = b.gate(Gate::Rz(Angle::pi(numerator, 4)?), &[q], &[])?;
		let source = b.finish()?;
		let mut graph = source.provenance().clone();
		let root = graph.rewrite(&[source.occurrence(id).or_fail()?.provenance], usize::MAX)?;
		let target = quest_math::Target {
			axis: quest_math::Axis::Z,
			angle: quest_math::AngleTarget::RationalPi {
				numerator: numerator.into(),
				denominator: 4.into(),
			},
		};
		let proof =
			generator.synthesize_rotation(&target, 0.1, 23, quest_math::Limits::default())?;
		let candidate = proof.candidate();
		verify_eq!(candidate.operations.is_empty(), numerator == 0)?;
		let mut outputs = Vec::new();
		for i in 0..candidate.operations.len() {
			outputs.push(
				if i == 0 {
					id
				} else {
					graph.allocate_occurrence()?
				}
				.into(),
			);
		}
		graph.append_evidence(
			Arc::new(CompilationEvidence {
				scope: EvidenceScope::HistoricalLocalCertificate,
				location: EvidenceLocation::Finite {
					occurrence: id.into(),
					targets: vec![q.into()],
					controls: vec![],
					outputs,
					input: source.snapshot_id(),
					output: root,
				},
				algorithm: generator.algorithm().into(),
				seed: 23,
				target: target.clone(),
				candidate: candidate.clone(),
				epsilon_bits: 0.1_f64.to_bits(),
				limits: quest_math::Limits::default(),
			}),
			usize::MAX,
		)?;
		let mut surviving = Vec::new();
		if numerator != 0 {
			let mut site = source.occurrence(id).or_fail()?.clone();
			site.provenance = graph.rewrite(&[root, root], usize::MAX)?;
			surviving.push(site);
		}
		let other = QuantumRegion::from_parts(
			source.owner(),
			1,
			0,
			vec![],
			surviving.clone(),
			vec![],
			source.limits(),
			Arc::new(graph.clone()),
		)?;
		let other = Routine::<Unitary>::from_region(&other, limits)?;
		let edited = QuantumRegion::from_parts(
			source.owner(),
			1,
			0,
			vec![],
			surviving,
			vec![],
			source.limits(),
			Arc::new(graph),
		)?;
		let child = Routine::<Unitary>::from_region(&edited, limits)?;
		// Both a deleted replacement and a surviving one retain evidence
		// when the same operations have fresh independent history owners.
		let compare = |handle| -> Result<_> {
			use crate::routine::inspect::{Checked, Digest};
			let mut digest = Digest::default();
			digest.checked([Checked::routine(handle)], limits)?;
			Ok(digest.finalize())
		};
		verify_eq!(compare(&child)?, compare(&other)?)?;
		if numerator == 0 {
			let empty = QuantumRegionBuilder::new(1, 0)?.finish()?;
			let blank = Routine::<Unitary>::from_region(&empty, limits)?;
			verify_ne!(compare(&child)?, compare(&blank)?)?;
		}
		let caller = single_wire(&[1, 2])?;
		let linked = link(
			&caller,
			&Captures::default(),
			&[
				Import::new(caller.routine_id(1), &child),
				Import::new(caller.routine_id(2), &other),
			],
			limits,
		)?;
		let bytes = save(&linked)?;
		let snapshot = source.snapshot_id().value();
		let input = source.occurrence(id).or_fail()?.provenance;
		let reference = [
			snapshot,
			u64::try_from(root.index())?,
			root.identity(),
			u64::try_from(generator.algorithm().len())?,
		];
		let bad = [
			snapshot,
			u64::try_from(input.index())?,
			input.identity(),
			u64::try_from(generator.algorithm().len())?,
		];
		expect_true!(load(&replace_reference(&bytes, &reference, &bad)?).is_err());
		let [_, at, identity, len] = reference;
		// A loaded historical input keeps its old numeric label. Matching a
		// live publication's label does not make these separate owners share.
		let forwarded = |data: &[u8]| -> Result<_> {
			use crate::routine::inspect::{Checked, Digest};
			let decoded = load(data)?;
			let (entry, _) = decoded.finite_certificates().next().or_fail()?;
			let restored = decoded.routine::<Unitary>(entry)?;
			let mut digest = Digest::default();
			digest.checked(
				[Checked::routine(&child), Checked::routine(&restored)],
				limits,
			)?;
			Ok(digest.finalize())
		};
		let unrelated = [edited.snapshot_id().value(), at, identity, len];
		verify_ne!(source.snapshot_id(), edited.snapshot_id())?;
		verify_eq!(
			forwarded(&bytes)?,
			forwarded(&replace_reference(&bytes, &reference, &unrelated)?)?
		)?;
		let never_allocated = [u64::MAX, at, identity, len];
		expect_true!(load(&replace_reference(&bytes, &reference, &never_allocated)?).is_err());
		let copy = load(&bytes)?;
		for checked in [&copy, &load(&save(&copy)?)?] {
			let mut records = checked.finite_certificates();
			let (_, previous) = records.next().or_fail()?;
			let (entry, certificates) = records.next().or_fail()?;
			expect_true!(Arc::ptr_eq(
				previous.first().or_fail()?,
				certificates.first().or_fail()?
			));
			let [certificate] = certificates else {
				return fail!("lost certificate");
			};
			expect_eq!(&certificate.target, &target);
			expect_eq!(&certificate.candidate, candidate);
			expect_eq!(certificate.seed, 23);
			let EvidenceLocation::Finite {
				input,
				output,
				occurrence,
				outputs,
				..
			} = &certificate.location
			else {
				return fail!("lost location");
			};
			expect_eq!(*input, source.snapshot_id());
			expect_eq!(outputs.len(), candidate.operations.len());
			let restored = checked.routine::<Unitary>(entry)?;
			let history = restored.finite_history().or_fail()?;
			expect_eq!(history.schedule().count(), usize::from(numerator != 0));
			if numerator != 0 {
				let current = history.schedule().next().or_fail()?;
				expect_eq!(occurrence.owner, current.owner());
				let (graph, site) = history.provenance(current).or_fail()?;
				expect_eq!(
					graph.source_leaves(*output, ExpansionLimits::default())?,
					vec![current]
				);
				expect_eq!(
					graph.source_leaves(site, ExpansionLimits::default())?,
					vec![current]
				);
				expect_true!(graph.node(root).is_err());
			}
		}
	}
	Ok(())
}

// Replace one complete, known historical reference in an otherwise genuine
// stream. Search for the unique certificate location, independent of offsets.
fn replace_reference(data: &[u8], from: &[u64], to: &[u64]) -> Result<Vec<u8>> {
	let words = |values: &[u64]| {
		values
			.iter()
			.flat_map(|n| n.to_le_bytes())
			.collect::<Vec<_>>()
	};
	let (needle, replacement) = (words(from), words(to));
	verify_eq!(needle.len(), replacement.len())?;
	let mut positions = data
		.windows(needle.len())
		.enumerate()
		.filter_map(|(i, w)| (w == needle).then_some(i));
	let index = positions.next().or_fail()?;
	verify_eq!(positions.next(), None)?;
	let mut copy = data.to_vec();
	copy.get_mut(index..)
		.and_then(|tail| tail.get_mut(..replacement.len()))
		.or_fail()?
		.copy_from_slice(&replacement);
	Ok(copy)
}
