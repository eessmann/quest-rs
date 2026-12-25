//! Optional candidate replacements. Certificates are owned independently of native resources.
//! Internal helpers remain crate-private for sibling beam adapters.
mod error;
mod support;
mod synthesis;
mod zx;

pub use error::WorkerError;
/// Value-only result of a tracked worker call (zero out-parameters).
#[cfg(feature = "workers")]
pub(crate) struct TrackedOutput<R> {
	pub(crate) region: crate::QuantumRegion,
	pub(crate) report: R,
	pub(crate) dispatched: Option<(usize, usize)>,
	pub(crate) local_work: u64,
}
/// Failure payload carrying dispatch window and local probe work by value.
#[cfg(feature = "workers")]
pub(crate) struct TrackedFailure {
	pub(crate) error: WorkerError,
	pub(crate) dispatched: Option<(usize, usize)>,
	pub(crate) local_work: u64,
}
#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam adapters"
)]
pub(crate) use support::candidate_replacement;
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam and structured worker adapters"
)]
pub(crate) use support::{ProvenanceBudget, admit_output, rotation, target_angle};
use support::{positional_controls, replacement};
#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam scheduler"
)]
pub(crate) use synthesis::synthesize_rotations_tracked;
pub use synthesis::{RotationCertificate, RotationSynthesisPasses, SynthesisReport};
#[cfg(feature = "workers")]
pub use zx::ZxPasses;
pub use zx::{ExactRegionCertificate, SkippedCandidate, ZxReport};
#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam scheduler and MITM adapter"
)]
pub(crate) use zx::{QuantumWindow, has_zx_window, quantum_window, zx_candidate_from_mode_tracked};

#[cfg(test)]
mod review_tests {
	#[cfg(feature = "workers")]
	use super::zx::quarter_turns;
	use super::*;
	use crate::Angle;
	use quest_math::{AngleTarget, Limits};

	use googletest::{Result, prelude::*};
	#[cfg(feature = "workers")]
	#[gtest]
	fn zx_quarter_turn_admission_retains_pi_conversion_obligation() -> Result<()> {
		let huge = dashu_int::IBig::from(10).pow(400);
		let angle = Angle::rational_pi(crate::RBig::from(huge))?;
		expect_eq!(quarter_turns(&angle), None);
		Ok(())
	}
	#[gtest]
	fn borrowed_negative_targets_preserve_identity_and_apply_leaf_bit_limits() -> Result<()> {
		let value = Angle::pi(3, 8)?;
		let negative = value.negated()?;
		expect_eq!(
			target_angle(&negative, Limits::default())?,
			AngleTarget::RationalPi {
				numerator: (-3).into(),
				denominator: 8.into()
			}
		);
		expect_true!(
			target_angle(
				&negative,
				Limits {
					coefficient_bits: 2,
					..Limits::default()
				}
			)
			.is_err()
		);
		let zero = Angle::radians(0.0)?.negated()?;
		expect_eq!(
			target_angle(&zero, Limits::default())?,
			AngleTarget::DyadicRadians {
				bits: (-0.0f64).to_bits()
			}
		);
		Ok(())
	}
}
