//! Portable reporting survives even where the unbound gate no longer exists.
use crate::{Angle, AngleData, FiniteSourceEvidence, Gate, QuantumRegionBuilder, RBig};
use googletest::prelude::*;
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
	let report = FiniteSourceEvidence::capture(&finite)?;
	let restored: FiniteSourceEvidence = serde_json::from_str(&serde_json::to_string(&report)?)?;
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
