use super::*;
mod columns;

// Rewrite one proof, leaving its candidate, history root and epsilon intact.
// Locate its unique target by the recorded seed and exact integer pair.
fn break_target(
	payload: &mut serde_json::Value,
	record: &crate::CompilationEvidence,
) -> Result<()> {
	use quest_math::{AngleTarget, Axis};
	use std::fmt::Write as _;
	verify_eq!(record.target.axis, Axis::Z)?;
	let AngleTarget::RationalPi {
		numerator,
		denominator,
	} = &record.target.angle
	else {
		return fail!("expected a pi multiple");
	};
	let encoded = |n: &dashu_int::IBig| -> Result<String> {
		let mut bytes = record.seed.to_le_bytes().to_vec();
		bytes.extend([2, 1]);
		for x in [n, denominator] {
			let data = x.to_le_bytes();
			bytes.extend(u64::try_from(data.len())?.to_le_bytes());
			bytes.extend_from_slice(&data);
		}
		let mut text = String::new();
		for byte in bytes {
			write!(text, "{byte:02x}")?;
		}
		Ok(text)
	};
	let before = encoded(numerator)?;
	let wrong = if *numerator == dashu_int::IBig::ZERO {
		denominator.clone()
	} else {
		dashu_int::IBig::ZERO
	};
	let after = encoded(&wrong)?;
	let mut false_target = record.target.clone();
	false_target.angle = AngleTarget::RationalPi {
		numerator: wrong,
		denominator: denominator.clone(),
	};
	verify_true!(matches!(
		quest_math::certify_rotation(
			&record.candidate,
			&false_target,
			record.epsilon_bits,
			record.limits
		),
		Err(quest_math::Error::NotCertified)
	))?;
	let data = payload["program"].as_str().or_fail()?;
	verify_eq!(data.matches(&before).count(), 1)?;
	payload["program"] = data.replace(&before, &after).into();
	Ok(())
}

fn synthesized(numerator: i64) -> Result<crate::Routine<crate::Unitary>> {
	use crate::{Angle, Gate, NativeSynthesis, QuantumRegionBuilder, Routine, Unitary, prelude::*};
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let target = [b.qubit(0)?];
	b.gate(Gate::Rz(Angle::pi(numerator, 2)?), &target, &[])?;
	if numerator != 0 {
		b.gate(Gate::H, &target, &[])?;
	}
	let (result, report) = b.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_math::Limits::default(),
	)?;
	verify_eq!(report.rotations.len(), 1)?;
	verify_eq!(result.occurrences().is_empty(), numerator == 0)?;
	Ok(Routine::<Unitary>::from_region(
		&result,
		crate::CompileLimits::default(),
	)?)
}

#[gtest]
fn nested_imports_replay_the_surviving_and_deleted_certificates_on_each_load() -> Result<()> {
	use quest_language::semantic::builder::imports::GateImports as _;
	let limits = ArtifactLimits::default();
	let selected = synthesized(0)?.select(&synthesized(1)?, limits.compile)?;
	let mut b = ProgramBuilder::new()?;
	let q = [b.qubit("q", 1)?, b.qubit("control", 1)?];
	let gate = b.import_gate("rotate", selected)?;
	let mut idle = crate::QuantumRegionBuilder::new(1, 0)?;
	idle.gate(crate::Gate::X, &[idle.qubit(0)?], &[])?;
	b.import_gate(
		"unused",
		crate::Routine::<crate::Unitary>::from_region(&idle.finish()?, limits.compile)?,
	)?;
	b.call_gate(&gate, &[], &q, &[])?;
	let (source, _) = b.into_invocation(limits.compile)?;
	let (path, dispatch) = prepare(&source)?;
	let mut encoded = Export::new(&source, &path, &dispatch).save(limits, 8)?;
	for edition in 0..2 {
		let loaded = load(&encoded, limits, 8)?;
		columns::compare(&loaded, None, false)?;
		verify_true!(loaded.finite_sources.is_empty())?;
		let mut kinds = Vec::new();
		for (_, records) in loaded.source.original().finite_certificates() {
			for record in records {
				quest_math::certify_rotation(
					&record.candidate,
					&record.target,
					record.epsilon_bits,
					record.limits,
				)?;
				kinds.push(record.candidate.operations.is_empty());
				let corrupted = mutate(&encoded, |payload| break_target(payload, record))?;
				let err = load(&corrupted, limits, 8).err().or_fail()?;
				verify_true!(
					matches!(&err,crate::ArtifactError::Invalid(reason) if reason.contains("tolerance"))
				)?;
			}
		}
		kinds.sort_unstable();
		verify_eq!(kinds, [false, true])?;
		let initial_rows = loaded.source.original().verified().program().routines.len();
		if edition == 1 {
			verify_lt!(
				loaded.source.verified().program().routines.len(),
				initial_rows
			)?;
			break;
		}
		let (edited, ()) = loaded
			.source
			.transform(|owner| owner.prune(&[], limits.compile).map(|v| (v, ())))?;
		verify_lt!(edited.verified().program().routines.len(), initial_rows)?;
		verify_ne!(
			edited.verified().snapshot(),
			loaded.source.verified().snapshot()
		)?;
		let (path, dispatch) = prepare(&edited)?;
		encoded = Export::new(&edited, &path, &dispatch).save(limits, 8)?;
	}
	Ok(())
}

#[gtest]
fn sparse_roots_survive_a_whole_and_an_embedded_roundtrip_once() -> Result<()> {
	use crate::{Angle, Gate, NativeSynthesis, QuantumRegionBuilder, prelude::*};
	let limits = ArtifactLimits::default();
	let mut empty = QuantumRegionBuilder::new(1, 0)?;
	empty.gate(Gate::Rz(Angle::pi(0, 1)?), &[empty.qubit(0)?], &[])?;
	let (deleted, _) = empty.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_math::Limits::default(),
	)?;
	let (whole, origin) = ProgramBuilder::checked_region(deleted.clone().bind(&[])?)?;
	let mut rotation = QuantumRegionBuilder::new(1, 0)?;
	let q = [rotation.qubit(0)?];
	rotation.gate(Gate::Rz(Angle::pi(1, 2)?), &q, &[])?;
	rotation.gate(Gate::H, &q, &[])?;
	let (surviving, _) = rotation.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_math::Limits::default(),
	)?;
	let mut builder = ProgramBuilder::new()?;
	let wires = [builder.qubit("q", 1)?];
	builder.region(deleted.bind(&[])?, &wires, &[])?;
	builder.region(surviving.bind(&[])?, &wires, &[])?;
	let (nested, embedded) = builder.into_invocation(limits.compile)?;
	for (source, whole, origins, expected) in [
		(&whole, Some(&origin), &[][..], vec![true]),
		(&nested, None, &embedded[..], vec![true, false]),
	] {
		let (path, dispatch) = prepare(source)?;
		let mut export = Export::new(source, &path, &dispatch);
		export.whole = whole;
		export.embedded = origins;
		let mut encoded = export.save(limits, 8)?;
		for _ in 0..2 {
			let loaded = load(&encoded, limits, 8)?;
			let states = loaded
				.finite_sources
				.iter()
				.flat_map(|report| &report.certificates)
				.map(|item| item.candidate.operations.is_empty())
				.collect::<Vec<_>>();
			verify_eq!(states, expected)?;
			let damaged = mutate(&encoded, |payload| {
				payload["records"]["finite_sources"][0]["certificates"][0]["target"]["angle"]["RationalPi"]
					["numerator"] = "1".into();
				Ok(())
			})?;
			verify_true!(
				matches!(load(&damaged,limits,8),Err(crate::ArtifactError::Invalid(why)) if why.contains("tolerance"))
			)?;
			encoded = resave(&loaded)?;
		}
	}
	Ok(())
}
