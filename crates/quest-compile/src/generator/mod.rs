//! Explicit candidate generation; every returned certificate remains independently checked.
#[cfg(feature = "synthesis")]
mod native;

#[cfg(feature = "synthesis")]
pub use native::NativeSynthesis;
#[cfg(feature = "synthesis")]
pub use quest_synthesis::{CancellationToken, SynthesisError, SynthesisOptions};

use quest_math::{ApproxCertificate, Limits, Target};

#[derive(Debug, thiserror::Error)]
pub enum GenerationError {
	#[error("independent candidate certificate rejected: {0}")]
	CertificateRejected(#[from] quest_math::Error),
	#[cfg(feature = "synthesis")]
	#[error(transparent)]
	Native(#[from] quest_synthesis::SynthesisError),
	#[cfg(feature = "workers")]
	#[error(transparent)]
	Process(#[from] quest_optimizer_client::Error),
}
/// Request-bounded candidate backend for the explicit rotation compilation pass.
pub trait RotationGenerator {
	#[must_use]
	fn algorithm(&self) -> &'static str {
		"custom-certified-rotation-v1"
	}
	/// # Errors
	/// Preserves mathematical rejection, work/precision exhaustion, cancellation and process failures.
	fn synthesize_rotation(
		&self,
		target: &Target,
		epsilon: f64,
		seed: u64,
		limits: Limits,
	) -> Result<ApproxCertificate, GenerationError>;
}
#[cfg(feature = "workers")]
impl RotationGenerator for quest_optimizer_client::Client {
	fn algorithm(&self) -> &'static str {
		"process-certified-rotation-v1"
	}
	fn synthesize_rotation(
		&self,
		target: &Target,
		epsilon: f64,
		seed: u64,
		limits: Limits,
	) -> Result<ApproxCertificate, GenerationError> {
		Ok(self.synthesize(target, epsilon, seed, limits)?)
	}
}

#[expect(
	clippy::redundant_pub_crate,
	reason = "Candidate verification is shared only by compiler passes"
)]
pub(crate) fn generate_checked(
	generator: &impl RotationGenerator,
	target: &Target,
	epsilon: f64,
	seed: u64,
	limits: Limits,
) -> Result<ApproxCertificate, GenerationError> {
	let proposed = generator.synthesize_rotation(target, epsilon, seed, limits)?;
	Ok(quest_math::certify_rotation(
		proposed.candidate(),
		target,
		epsilon.to_bits(),
		limits,
	)?)
}
