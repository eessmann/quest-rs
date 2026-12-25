//! Portable in-process rotation synthesis adapter.
use super::{GenerationError, RotationGenerator};
use quest_math::{ApproxCertificate, Limits, Target};

/// Portable in-process synthesis. Construction never starts a search.
#[derive(Debug, Clone, Default)]
pub struct NativeSynthesis {
	options: quest_synthesis::SynthesisOptions,
}
impl NativeSynthesis {
	#[must_use]
	pub const fn new(options: quest_synthesis::SynthesisOptions) -> Self {
		Self { options }
	}
}
impl RotationGenerator for NativeSynthesis {
	fn algorithm(&self) -> &'static str {
		quest_synthesis::ROTATION_ALGORITHM
	}
	fn synthesize_rotation(
		&self,
		target: &Target,
		epsilon: f64,
		seed: u64,
		limits: Limits,
	) -> Result<ApproxCertificate, GenerationError> {
		let mut options = self.options.clone();
		options.seed = seed;
		// Both backend policy and per-pass limits are ceilings; neither may relax the other.
		options.limits = quest_math::Limits {
			qubits: limits.qubits.min(options.limits.qubits),
			gates: limits.gates.min(options.limits.gates),
			coefficient_bits: limits.coefficient_bits.min(options.limits.coefficient_bits),
			precision_bits: limits.precision_bits.min(options.limits.precision_bits),
			bytes: limits.bytes.min(options.limits.bytes),
			taylor_terms: limits.taylor_terms.min(options.limits.taylor_terms),
		};
		Ok(
			quest_synthesis::approximate_rotation(target, epsilon.to_bits(), options)?
				.certificate()
				.clone(),
		)
	}
}
