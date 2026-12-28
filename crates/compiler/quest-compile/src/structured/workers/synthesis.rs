//! Single-qubit rotation synthesis for verified structured SSA.
use super::super::exact::ResolvedGate;
use super::super::{Program, Verified};
use super::common::{StructuredSynthesisReport, StructuredWorkerError, budget};
use crate::LanguageError;
use quest_language::GateKind as G;
use quest_math::{ApproxCertificate, Limits};

type Result<T> = std::result::Result<T, StructuredWorkerError>;

#[derive(Default)]
pub(super) struct RotationCounter {
	pub(super) rotations: usize,
}
#[derive(Debug, thiserror::Error)]
#[error("quantum observation or trace count overflow prevents a deterministic bound")]
pub(super) struct UnprovedTrace;
impl quest_language::vm::QuantumBackend for RotationCounter {
	type Error = UnprovedTrace;
	fn apply_gate(
		&mut self,
		request: quest_language::vm::GateRequest<'_>,
	) -> std::result::Result<(), Self::Error> {
		if matches!(request.gate, G::Rx | G::Ry | G::Rz) {
			self.rotations = self.rotations.checked_add(1).ok_or(UnprovedTrace)?;
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::result::Result<bool, Self::Error> {
		Err(UnprovedTrace)
	}
	fn reset(&mut self, _: usize) -> std::result::Result<(), Self::Error> {
		Err(UnprovedTrace)
	}
	fn barrier(&mut self, _: &[usize]) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
}
pub(super) fn synthesize_gate(
	resolved: &ResolvedGate,
	bits: u64,
	exact_angle: Option<&crate::Angle>,
	client: &impl crate::RotationGenerator,
	epsilon: f64,
	seed: u64,
	limits: Limits,
) -> Result<quest_math::ControlledApproxCertificate> {
	let angle = if resolved.inverse {
		(-f64::from_bits(bits)).to_bits()
	} else {
		bits
	};
	let axis = match resolved.gate {
		G::Rx => quest_math::Axis::X,
		G::Ry => quest_math::Axis::Y,
		_ => quest_math::Axis::Z,
	};
	let certificate: ApproxCertificate = crate::generator::generate_checked(
		client,
		&quest_math::Target {
			axis,
			angle: if let Some(exact) = exact_angle {
				crate::workers::target_angle(
					&if resolved.inverse {
						exact
							.negated()
							.map_err(crate::Error::from)
							.map_err(LanguageError::from)?
					} else {
						exact.clone()
					},
					limits,
				)?
			} else {
				quest_math::AngleTarget::DyadicRadians { bits: angle }
			},
		},
		epsilon,
		seed,
		limits,
	)?;
	let controls = resolved
		.controls
		.iter()
		.enumerate()
		.map(|(i, &positive)| {
			Ok(quest_math::Control {
				qubit: i.checked_add(1).ok_or_else(|| budget("control index"))?,
				positive,
			})
		})
		.collect::<Result<Vec<_>>>()?;
	let certificate = quest_math::lift_controlled_rotation(
		&certificate,
		resolved.wires.len(),
		0,
		&controls,
		limits,
	)?;
	Ok(certificate)
}

impl StructuredSynthesisReport {
	pub(super) fn evidence(
		&self,
		algorithm: &str,
		limits: Limits,
	) -> Result<Vec<crate::CompilationEvidence>> {
		let (
			crate::OptimizerSnapshot::Structured(input),
			crate::OptimizerSnapshot::Structured(output),
		) = (self.claim().input(), self.claim().output())
		else {
			return Err(crate::Error::InvalidId.into());
		};
		Ok(self
			.rotations
			.iter()
			.map(|rotation| {
				let certificate = rotation.certificate.base();
				crate::CompilationEvidence {
					scope: crate::EvidenceScope::HistoricalLocalCertificate,
					location: crate::EvidenceLocation::Structured {
						block: rotation.occurrence.block,
						instruction: rotation.occurrence.instruction,
						span: rotation.occurrence.span,
						interface: rotation.interface.clone(),
						outputs: rotation.outputs.clone(),
						input,
						output,
					},
					algorithm: algorithm.into(),
					seed: rotation.seed,
					target: certificate.target().clone(),
					candidate: certificate.candidate().clone(),
					epsilon_bits: certificate.epsilon_bits(),
					limits,
				}
			})
			.collect())
	}
}

impl Program<Verified> {
	/// Synthesize every bound Rx/Ry/Rz occurrence using a full-phase local certificate.
	/// Static nonaliased operands and constant parameters are required; classical
	/// optimization can expose constants first. Source syntax remains the export authority.
	/// # Errors
	/// Rejects unbound rotations, worker/certificate failures and bounded edit resources.
	pub fn synthesize_rotations(
		self,
		client: &impl crate::RotationGenerator,
		epsilon: f64,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, StructuredSynthesisReport)> {
		let captures = self.state.captures.clone();
		let exact = self.state.exact_captures.clone();
		self.transform_ssa(|verified| {
			super::linear::synthesize_rotations(
				&verified, &captures, &exact, client, epsilon, seed, limits,
			)
		})
		.and_then(|(mut program, report)| {
			let evidence = if report.rotations.is_empty() {
				vec![]
			} else {
				report.evidence(client.algorithm(), limits)?
			};
			if report.claim().kind() != crate::PassClaim::Unchanged
				&& let Ok(step) = crate::PortableScopedClaim::from_scoped(*report.claim())
			{
				let _ = program
					.state
					.provenance
					.advance(step, report.operator_error_bound());
			}
			Ok((program.retain_compilation_evidence(evidence)?, report))
		})
	}
}
