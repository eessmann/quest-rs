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
