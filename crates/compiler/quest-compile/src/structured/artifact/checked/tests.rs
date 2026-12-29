//! Portable reporting survives even where the unbound gate no longer exists.
use super::Export;
use crate::{Angle, AngleData, FiniteSourceEvidence, Gate, QuantumRegionBuilder, RBig};
use crate::{
	ArtifactLimits, OptimizerSnapshot, PortableProvenance, ProgramBuilder,
	structured::source::Invocation,
};
use googletest::prelude::*;
use quest_language::vm::direct::prepared::{PreparedDispatch, prepare_dispatch};

#[gtest]
fn finite_reports_distinguish_pi_leaves_affine_zero_and_signed_radians() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = [b.qubit(0)?];
	for a in [
		Angle::pi(1, 1)?,
		Angle::affine(RBig::ZERO, RBig::ONE)?,
		Angle::radians(-0.0)?,
	] {
		b.gate(Gate::Rz(a), &q, &[])?;
	}
	let finite = b.finish()?.bind(&[])?;
	let (source, origin) = ProgramBuilder::checked_region(finite)?;
	let (path, dispatch) = prepare(&source)?;
	let mut export = Export::new(&source, &path, &dispatch);
	export.whole = Some(&origin);
	let (records, _) = export.admit(ArtifactLimits::default())?;
	let [report] = records.finite_sources.as_slice() else {
		return fail!("missing finite history");
	};
	let restored: FiniteSourceEvidence = serde_json::from_str(&serde_json::to_string(report)?)?;
	let mut targets = restored
		.occurrences
		.iter()
		.flat_map(|o| o.targets.iter().flatten());
	verify_true!(
		matches!(targets.next(), Some(AngleData::RationalPi { numerator, denominator }) if numerator == "1" && denominator == "1")
	)?;
	let Some(AngleData::Affine {
		radians_numerator,
		radians_denominator,
		pi_numerator,
		pi_denominator,
	}) = targets.next()
	else {
		return fail!("expected affine target");
	};
	verify_eq!(radians_numerator, "0")?;
	verify_eq!(radians_denominator, "1")?;
	verify_eq!(pi_numerator, "1")?;
	verify_eq!(pi_denominator, "1")?;
	let Some(AngleData::Opaque { bits }) = targets.next() else {
		return fail!("expected opaque radians");
	};
	verify_eq!(*bits, (-0.0_f64).to_bits())?;
	verify_true!(targets.next().is_none())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn sparse_certificates_are_rechecked_after_a_replacement_disappears() -> Result<()> {
	use crate::{ArtifactError, NativeSynthesis, prelude::*};
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::Rz(Angle::pi(0, 1)?), &[b.qubit(0)?], &[])?;
	let (synthesized, report) = b.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_math::Limits::default(),
	)?;
	verify_eq!(report.rotations.len(), 1)?;
	verify_true!(synthesized.occurrences().is_empty())?;
	let mut records = FiniteSourceEvidence::capture(&synthesized.bind(&[])?)?;
	verify_true!(records.occurrences.is_empty())?;
	verify_eq!(records.certificates.len(), 1)?;
	let verify = |records: &FiniteSourceEvidence, bytes| {
		records.admit(&mut super::Budget(
			quest_language::semantic::CompileLimits {
				storage_bytes: bytes,
				..Default::default()
			},
		))
	};
	let ceiling = quest_language::semantic::CompileLimits::default().storage_bytes;
	verify(&records, ceiling)?;
	let mut low = 0;
	let mut high = ceiling;
	while low < high {
		let mid = low.midpoint(high);
		match verify(&records, mid) {
			Ok(()) => high = mid,
			Err(ArtifactError::Budget) => low = mid.saturating_add(1),
			Err(error) => return fail!("{error:?}"),
		}
	}
	verify(&records, high)?;
	verify_true!(matches!(
		verify(&records, high.checked_sub(1).or_fail()?),
		Err(ArtifactError::Budget)
	))?;
	let certificate = records.certificates.first_mut().or_fail()?;
	certificate.target.angle = quest_math::AngleTarget::RationalPi {
		numerator: 1.into(),
		denominator: 1.into(),
	};
	verify_true!(matches!(
		verify(&records, ceiling),
		Err(ArtifactError::Invalid(_))
	))
}

fn prepare(source: &Invocation) -> Result<(PortableProvenance, PreparedDispatch)> {
	let path =
		PortableProvenance::unchanged(OptimizerSnapshot::Structured(source.verified().snapshot()));
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		quest_language::vm::InterpreterLimits::default(),
	)?;
	Ok((path, dispatch))
}

#[gtest]
fn historical_input_bindings_must_match_the_current_interface() -> Result<()> {
	use quest_language::{
		classical::ScalarValue,
		semantic::builder::Bool,
		vm::{ClassicalValue, RunInputs},
	};
	let mut b = ProgramBuilder::new()?;
	let flag = b.input::<Bool>("flag")?;
	let read = b.read(&flag)?;
	b.output("out", &read)?;
	let (source, _) = b.into_invocation(crate::CompileLimits::default())?;
	let mut inputs = RunInputs::default();
	inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(true)))?;
	let (bound, record) = source.specialize(&inputs, false, crate::CompileLimits::default())?;
	let (path, dispatch) = prepare(&bound)?;
	let mut export = Export::new(&bound, &path, &dispatch);
	let limits = ArtifactLimits::default();
	verify_true!(export.save(limits, 8).is_err())?;
	export.specializations = std::slice::from_ref(&record);
	let encoded = export.save(limits, 8)?;
	let loaded = super::load(&encoded, limits, 8)?;
	verify_eq!(loaded.specializations.len(), 1)?;
	let duplicate = [record.clone(), record.clone()];
	export.specializations = &duplicate;
	verify_true!(export.save(limits, 8).is_err())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn signed_deletions_retain_their_lift_limits_and_charge_every_wire_first() -> Result<()> {
	use crate::{ArtifactError, Control, ControlState, NativeSynthesis, prelude::*};
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	b.gate(
		Gate::Rz(Angle::pi(0, 1)?),
		&[b.qubit(0)?],
		&[Control::new(b.qubit(1)?, ControlState::Zero)],
	)?;
	let (synthesized, _) = b.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_math::Limits::default(),
	)?;
	let mut records = FiniteSourceEvidence::capture(&synthesized.bind(&[])?)?;
	let verify = |records: &FiniteSourceEvidence, nodes| {
		records.admit(&mut super::Budget(
			quest_language::semantic::CompileLimits {
				nodes,
				..Default::default()
			},
		))
	};
	// Two history nodes and one edge, one certificate, two wires, one base comparison.
	verify(&records, 7)?;
	verify_true!(matches!(verify(&records, 6), Err(ArtifactError::Budget)))?;
	records.certificates.first_mut().or_fail()?.limits.qubits = 1;
	verify_true!(verify(&records, 64).is_err())?;
	let proof = records.certificates.first_mut().or_fail()?;
	proof.limits.qubits = 4;
	let crate::EvidenceLocation::Finite { controls, .. } = &mut proof.location else {
		return fail!("expected finite location");
	};
	let control = *controls.first().or_fail()?;
	records.num_qubits = 256;
	for index in 2..256 {
		let mut added = control;
		added.qubit.index = index;
		controls.push(added);
	}
	verify_true!(matches!(verify(&records, 4), Err(ArtifactError::Budget)))?;
	verify_true!(verify(&records, 1024).is_err())
}

#[gtest]
fn oversized_target_lists_are_refused_before_parsing_coefficients() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::Rz(Angle::pi(1, 3)?), &[b.qubit(0)?], &[])?;
	let mut report = FiniteSourceEvidence::capture(&b.finish()?.bind(&[])?)?;
	let targets = &mut report.occurrences.first_mut().or_fail()?.targets;
	targets.resize(
		10_000,
		Some(AngleData::RationalPi {
			numerator: "1".into(),
			denominator: "3".into(),
		}),
	);
	let short = quest_language::semantic::CompileLimits {
		nodes: 2,
		..Default::default()
	};
	verify_true!(matches!(
		report.admit(&mut super::Budget(short)),
		Err(crate::ArtifactError::Budget)
	))
}

#[gtest]
fn sparse_history_leaves_identity_space_for_omitted_nodes() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = [b.qubit(0)?];
	for gate in [Gate::H, Gate::X, Gate::Z] {
		b.gate(gate, &q, &[])?;
	}
	let mut report = FiniteSourceEvidence::capture(&b.finish()?.bind(&[])?)?;
	report.occurrences.retain(|o| o.index != 1);
	report.history.retain(|o| o.id.index() != 1);
	let mut verify = |first: u64, last: u64| -> Result<_> {
		for node in &mut report.history {
			let index = node.id.index();
			let identity = if index == 0 { first } else { last };
			node.id =
				serde_json::from_value(serde_json::json!({"index":index,"identity":identity}))?;
			let site = report
				.occurrences
				.iter_mut()
				.find(|o| o.index == index)
				.or_fail()?;
			site.provenance = node.id;
		}
		Ok(report.admit(&mut super::Budget(crate::CompileLimits::default())))
	};
	verify(1, 3)??;
	verify(1, 100)??;
	verify_true!(matches!(
		verify(1, 2)?,
		Err(crate::ArtifactError::Invalid(_))
	))
}

#[cfg(feature = "synthesis")]
#[gtest]
fn an_unfunded_output_list_fails_before_inspecting_its_final_reference() -> Result<()> {
	use crate::{ArtifactError, NativeSynthesis, prelude::*};
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::Rz(Angle::pi(0, 1)?), &[b.qubit(0)?], &[])?;
	let (synthesized, _) = b.finish()?.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_math::Limits::default(),
	)?;
	let mut records = FiniteSourceEvidence::capture(&synthesized.bind(&[])?)?;
	let proof = records.certificates.first_mut().or_fail()?;
	let crate::EvidenceLocation::Finite {
		occurrence,
		outputs,
		..
	} = &mut proof.location
	else {
		return fail!("expected finite location");
	};
	records.next_occurrence = 256;
	for index in 0..records.next_occurrence {
		let mut id = *occurrence;
		id.index = index;
		outputs.push(id);
		proof.candidate.operations.push(quest_math::Operation {
			gate: quest_math::Gate::X,
			targets: vec![0],
			controls: vec![],
		});
	}
	outputs.last_mut().or_fail()?.owner = u64::MAX;
	let mut short = super::Budget(quest_language::semantic::CompileLimits {
		nodes: 6,
		..Default::default()
	});
	verify_true!(matches!(
		records.admit(&mut short),
		Err(ArtifactError::Budget)
	))?;
	verify_true!(matches!(
		records.admit(&mut super::Budget(crate::CompileLimits::default())),
		Err(ArtifactError::Invalid(_))
	))
}

#[cfg(feature = "synthesis")]
#[gtest]
fn a_real_structured_rewrite_retains_its_claim_and_local_wires() -> Result<()> {
	use crate::{BudgetLedger, NativeSynthesis, StructuredRotationSynthesisPass};
	use quest_language::GateKind;
	let mut b = ProgramBuilder::new()?;
	let q = [b.qubit("q", 1)?];
	let angle = [b.angle(Angle::pi(1, 2)?)?];
	b.gate(GateKind::Rz, &angle, &q)?;
	let limits = ArtifactLimits::default();
	let (source, _) = b.into_invocation(limits.compile)?;
	let (path, old_dispatch) = prepare(&source)?;
	let ledger = BudgetLedger::new(crate::OptimizationLimits::default());
	let edit = source.publication(&path)?.synthesize_rotations(
		StructuredRotationSynthesisPass {
			client: &NativeSynthesis::default(),
			epsilon_per_rotation: 0.1,
			seed: 31,
			limits: quest_math::Limits::default(),
		},
		&ledger,
	)?;
	verify_eq!(edit.report.rotations.len(), 1)?;
	let (_, dispatch) = prepare(&edit.invocation)?;
	verify_true!(
		Export::new(&edit.invocation, &path, &dispatch)
			.admit(limits)
			.is_err()
	)?;
	verify_true!(
		Export::new(&edit.invocation, &edit.provenance, &old_dispatch)
			.admit(limits)
			.is_err()
	)?;
	let mut export = Export::new(&edit.invocation, &edit.provenance, &dispatch);
	export.evidence = &edit.evidence;
	let (records, _) = export.admit(limits)?;
	verify_eq!(records.claims.len(), 1)?;
	verify_eq!(records.evidence.len(), 1)?;
	let loaded = super::load(&export.save(limits, 8)?, limits, 8)?;
	verify_eq!(loaded.evidence.len(), 1)?;
	verify_eq!(loaded.path.historical_claims(), records.claims.as_slice())?;
	verify_eq!(
		loaded.path.claim().kind(),
		crate::PortableClaimKind::Unchanged
	)?;
	verify_true!(loaded.path.operator_error_bound().is_none())?;
	let mut missing = edit.evidence.clone();
	let crate::EvidenceLocation::Structured { outputs, .. } =
		&mut missing.first_mut().or_fail()?.location
	else {
		return fail!("expected structured certificate");
	};
	verify_false!(outputs.is_empty())?;
	outputs.clear();
	export.evidence = &missing;
	expect_true!(export.save(limits, 8).is_err());
	let mut damaged = edit.evidence.clone();
	let crate::EvidenceLocation::Structured { interface, .. } =
		&mut damaged.first_mut().or_fail()?.location
	else {
		return fail!("expected structured certificate");
	};
	interface.clear();
	export.evidence = &damaged;
	verify_true!(export.admit(limits).is_err())
}
