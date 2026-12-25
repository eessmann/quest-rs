#![cfg(feature = "certification")]
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Small admitted byte counts in accounting assertions"
)]
use googletest::{expect_that, expect_true, gtest, matchers::*};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsp::certification::{
	CertificationAttempt, CertificationBuilder, CertificationPolicy, CertifiedProjectorPhases,
};
use quest_qsvt::canonical::Canonical;
use quest_qsvt::matching::MatchingEncoding;
use quest_qsvt::reciprocal::{ReciprocalPolynomial, SpectralBounds, SpectralEvidence};
use quest_qsvt::replay::{ReplayEncoding, ReplayTransform, TransformSchedule};
use quest_qsvt::structured::{ShiftRegister, TensorShiftEncoding};
use quest_qsvt::{Complex64, NumericalPolicy};

fn certificate() -> googletest::Result<CertifiedProjectorPhases> {
	let bounds = SpectralBounds::new(
		1.0,
		1.0,
		SpectralEvidence::Analytic {
			description: "unit singular value".into(),
		},
	)?;
	let polynomial =
		ReciprocalPolynomial::geometric(&bounds, 1.0, 1e-3, 3, NumericalPolicy::default())?;
	Ok(CertificationBuilder::new()
		.candidate(polynomial.synthesize(quest_qsp::Policy::default())?)
		.policy(CertificationPolicy::default())?
		.certify()?
		.certify_projector_phases(CertificationPolicy::default())?)
}
fn shift() -> quest_qsvt::Result<TensorShiftEncoding> {
	TensorShiftEncoding::new(
		2,
		vec![ShiftRegister::new(0, 2, 1)?],
		NumericalPolicy::default(),
	)
}
fn matching() -> googletest::Result<MatchingEncoding> {
	let matrix = SparseMatrix::from_triplets(
		2,
		3,
		SparseFormat::Csr,
		vec![
			(0, 1, Complex64::new(0.3, 0.2)),
			(1, 0, Complex64::new(-0.7, 0.1)),
		],
		SparseLimits::default(),
	)?;
	Ok(MatchingEncoding::from_sparse(
		&matrix,
		NumericalPolicy::default(),
	)?)
}
fn admits_exactly_what_it_retains<E: ReplayEncoding>(encoding: &E) -> googletest::Result<()> {
	let build = |max_bytes| -> googletest::Result<_> {
		Ok(ReplayTransform::from_certified_projector(
			encoding.clone(),
			certificate()?,
			NumericalPolicy { max_bytes },
		))
	};
	let retained = build(NumericalPolicy::default().max_bytes)??.retained_bytes()?;
	expect_that!(build(retained)??.retained_bytes()?, eq(retained));
	expect_true!(matches!(
		build(retained - 1)?,
		Err(quest_qsvt::Error::Budget(_))
	));
	Ok(())
}

// Catches counting the phases or the schedule struct twice, charging the
// verification peak, and a pre-check that disagrees with the retained footprint.
#[gtest]
fn certified_transform_admits_exactly_its_retained_bytes() -> googletest::Result<()> {
	admits_exactly_what_it_retains(&shift()?)?;
	admits_exactly_what_it_retains(&matching()?)?;
	Ok(())
}

// Catches retaining the verifier's freed working memory for the transform's life.
#[gtest]
fn certified_transform_charges_the_certificate_storage_and_not_its_envelope()
-> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let certificate = certificate()?;
	let source = certificate.source_candidate();
	let complex = source.target().len()
		+ source.conjugate_complement().len()
		+ certificate.source_coefficients().len();
	let arrays = complex * size_of::<Complex64>()
		+ size_of_val(source.controls())
		+ size_of_val(source.phases())
		+ size_of_val(certificate.values());
	let envelope = certificate
		.attempts()
		.iter()
		.map(CertificationAttempt::modeled_peak_bytes)
		.max();
	let kept = certificate.retained_bytes()?;
	expect_that!(kept, ge(arrays));
	expect_that!(Some(kept), lt(envelope));

	let encoding = shift()?;
	let schedule = TransformSchedule::from_parts(
		encoding.descriptor()?,
		certificate.values().to_vec(),
		certificate.readout_phase(),
		policy,
	)?;
	let uncertified = ReplayTransform::from_schedule(encoding.clone(), schedule, policy)?;
	let certified = ReplayTransform::from_certified_projector(encoding, certificate, policy)?;
	expect_that!(
		certified.retained_bytes()? - uncertified.retained_bytes()?,
		eq(kept)
	);
	Ok(())
}

// Catches ranks agreeing on a schedule whose response bound only some of them certified.
#[gtest]
fn a_certified_response_bound_is_part_of_the_canonical_schedule() -> googletest::Result<()> {
	let bytes = |schedule: &TransformSchedule| {
		let mut bytes = Vec::new();
		schedule.encode(&mut |chunk: &[u8]| bytes.extend_from_slice(chunk));
		bytes
	};
	let policy = NumericalPolicy::default();
	let certificate = certificate()?;
	let certified =
		TransformSchedule::from_certified_projector(shift()?.descriptor()?, &certificate, policy)?;
	let supplied = TransformSchedule::from_parts(
		shift()?.descriptor()?,
		certificate.values().to_vec(),
		certificate.readout_phase(),
		policy,
	)?;
	expect_true!(bytes(&certified) != bytes(&supplied));
	Ok(())
}
