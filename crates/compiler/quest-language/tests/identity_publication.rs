//! Public bound APIs must never assign one executable another's binding.
use googletest::prelude::*;
use quest_language::{
	Angle,
	quantum::{BoundRegion, Gate, QuantumRegionBuilder},
};

fn cannot_adopt(source: BoundRegion, candidate: BoundRegion) -> Result<()> {
	verify_eq!(source.provenance().owner(), candidate.provenance().owner())?;
	verify_ne!(source.instructions(), candidate.instructions())?;
	let old_source = source.clone();
	let old_candidate = candidate.clone();
	// Structural checks may accept replacement gates. They never return
	// an executable or confer the original region’s binding on the proposal.
	let () = source.check_exact_rewrite(
		candidate.instructions(),
		candidate.dependencies(),
		candidate.provenance(),
	)?;
	for (before, after) in [(old_source, source), (old_candidate, candidate)] {
		expect_eq!(before.snapshot_id(), after.snapshot_id());
		expect_eq!(before.source_snapshot_id(), after.source_snapshot_id());
		expect_eq!(before.binding_storage(), after.binding_storage());
		expect_eq!(before.instructions(), after.instructions());
	}
	Ok(())
}

#[gtest]
fn a_circuit_and_its_adjoint_cannot_adopt_each_others_source() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::T, &[builder.qubit(0)?], &[])?;
	let ideal = builder.finish()?;
	let adjoint = ideal.clone().into_unitary()?.adjoint()?.into_program();
	cannot_adopt(ideal.bind(&[])?, adjoint.bind(&[])?)
}

#[gtest]
fn two_bindings_cannot_mix_gate_values_and_parameters() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let parameter = builder.parameter("theta")?;
	builder.gate(
		Gate::Rz(Angle::parameter(parameter)?),
		&[builder.qubit(0)?],
		&[],
	)?;
	let ideal = builder.finish()?;
	cannot_adopt(
		ideal.clone().bind(&[(parameter, 0.5)])?,
		ideal.bind(&[(parameter, 1.0)])?,
	)
}

#[gtest]
fn reconstruction_rejects_swapped_ids_on_unchanged_source_leaves() -> Result<()> {
	use quest_language::quantum::{Error, QuantumRegion};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::T, &[q], &[])?;
	let region = builder.finish()?;
	let mut occurrences = region.occurrences().clone();
	let [h, t] = occurrences.as_mut_slice() else {
		return fail!("expected H and T");
	};
	std::mem::swap(&mut h.id, &mut t.id);
	let rebuilt = QuantumRegion::from_parts(
		region.owner(),
		1,
		0,
		vec![],
		occurrences,
		vec![],
		region.limits(),
		region.provenance_arc().clone(),
	);
	expect_true!(matches!(rebuilt, Err(Error::InvalidId)));
	Ok(())
}

#[gtest]
fn reconstruction_cannot_erase_an_unused_parameter() -> Result<()> {
	use quest_language::quantum::{Error, QuantumRegion};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.parameter("unused")?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let region = builder.finish()?;
	let rebuilt = QuantumRegion::from_parts(
		region.owner(),
		1,
		0,
		vec![],
		region.occurrences().clone(),
		vec![],
		region.limits(),
		region.provenance_arc().clone(),
	);
	expect_true!(matches!(rebuilt, Err(Error::InvalidId)));
	Ok(())
}

#[gtest]
fn exact_validation_preserves_the_region_storage_limit() -> Result<()> {
	use quest_language::quantum::{Error, ProgramLimits, SourceSpan};
	let mut builder = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_operations: 1,
			..ProgramLimits::default()
		},
	)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let bound = builder.finish()?.bind(&[])?;
	let mut candidate = bound.instructions().to_vec();
	candidate.first_mut().or_fail()?.source = Some(SourceSpan::new("x".repeat(4097), 0, 1)?);
	expect_true!(matches!(
		bound.check_exact_rewrite(&candidate, &[], bound.provenance()),
		Err(Error::Budget(_))
	));
	Ok(())
}
