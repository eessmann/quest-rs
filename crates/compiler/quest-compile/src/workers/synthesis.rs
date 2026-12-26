//! Single-qubit rotation synthesis pass with independent certification.
use super::{
	ProvenanceBudget, WorkerError, admit_output, positional_controls, replacement, rotation,
};
use crate::{Control, Error, OccurrenceId, ProvenanceGraph, ProvenanceId, QuantumRegion, QubitId};
use quest_language::quantum::model::SemanticOperation;
use quest_math::{ApproxCertificate, Limits, RBig};
use std::sync::Arc;

/// Certificate for one source occurrence, with its physical ordered interface.
#[derive(Debug, Clone)]
pub struct RotationCertificate {
	pub occurrence: OccurrenceId,
	pub input: ProvenanceId,
	pub provenance: ProvenanceId,
	pub targets: Arc<[QubitId]>,
	pub controls: Arc<[Control]>,
	pub seed: u64,
	pub certificate: ApproxCertificate,
}
#[derive(Debug, Clone)]
pub struct SynthesisReport {
	claim: crate::ScopedClaim,
	pub rotations: Vec<RotationCertificate>,
	/// Sum of requested certified local bounds, only through exact unitary operations.
	/// None retains local certificates without claiming a whole-program bound.
	operator_error_bound: Option<RBig>,
	pub provenance: Arc<ProvenanceGraph>,
	pub before_operations: usize,
	pub after_operations: usize,
}
impl SynthesisReport {
	/// Whole-program error only when all effects admit composition.
	#[must_use]
	pub const fn operator_error_bound(&self) -> Option<&RBig> {
		self.operator_error_bound.as_ref()
	}

	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
}

/// Compiler extension over shared semantic capabilities.
pub trait RotationSynthesisPasses: Sized {
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn synthesize_rotations(
		self,
		client: &impl crate::RotationGenerator,
		epsilon_per_rotation: f64,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, SynthesisReport), WorkerError>;
}
impl RotationSynthesisPasses for QuantumRegion {
	/// Explicit single-qubit synthesis. Every admitted rotation must receive a
	/// full-phase certificate; any failure returns an error. At most 32 requests
	/// and 16384 output operations are admitted per invocation.
	/// The error tolerance must be finite and strictly between zero and one.
	/// Immediate provenance references, reports and retained history are bounded by
	/// the smaller of `limits.bytes` and 64 MiB across the invocation.
	/// # Errors
	/// Rejects unbound rotation angles, unsupported ordering, budgets and failed certificates.
	fn synthesize_rotations(
		self,
		client: &impl crate::RotationGenerator,
		epsilon_per_rotation: f64,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, SynthesisReport), WorkerError> {
		#[cfg(feature = "workers")]
		{
			synthesize_rotations_tracked(self, client, epsilon_per_rotation, seed, limits)
				.map(|out| (out.region, out.report))
				.map_err(|failure| failure.error)
		}
		#[cfg(not(feature = "workers"))]
		{
			synthesize_rotations_inner(self, client, epsilon_per_rotation, seed, limits)
		}
	}
}

#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	clippy::too_many_lines,
	reason = "Internal beam dispatch tracking helper must not enter the public facade"
)]
pub(crate) fn synthesize_rotations_tracked(
	source: QuantumRegion,
	client: &impl crate::RotationGenerator,
	epsilon_per_rotation: f64,
	seed: u64,
	limits: Limits,
) -> Result<super::TrackedOutput<SynthesisReport>, super::TrackedFailure> {
	let mut dispatched = None;
	let result = (|| -> Result<(QuantumRegion, SynthesisReport), WorkerError> {
		if !epsilon_per_rotation.is_finite()
			|| epsilon_per_rotation <= 0.0
			|| epsilon_per_rotation >= 1.0
		{
			return Err(WorkerError::Budget("rotation tolerance"));
		}
		if !source.explicit_edges().is_empty() {
			return Err(WorkerError::Ordering);
		}
		let mut report = SynthesisReport {
			claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Region(
				source.snapshot_id(),
			)),
			rotations: Vec::new(),
			operator_error_bound: source
				.occurrences()
				.iter()
				.all(|o| o.operation.exact_unitary())
				.then(|| RBig::from(0)),
			provenance: Arc::clone(source.provenance_arc()),
			before_operations: source.occurrences().len(),
			after_operations: 0,
		};
		let epsilon = quest_math::dyadic_from_bits(epsilon_per_rotation.to_bits(), limits)?;
		let mut budget = ProvenanceBudget::new(limits);
		let mut graph = budget.edit(&source)?;
		let mut output = Vec::new();
		for (offset, occurrence) in source.occurrences().iter().enumerate() {
			if let Some(target) = rotation(&occurrence.operation, limits)? {
				if report.rotations.len() >= 32 {
					return Err(WorkerError::Budget("synthesis requests"));
				}
				let request_seed = seed
					.checked_add(
						u64::try_from(report.rotations.len())
							.map_err(|_| WorkerError::Budget("seed"))?,
					)
					.ok_or(WorkerError::Budget("seed"))?;
				let end = offset
					.checked_add(1)
					.ok_or(WorkerError::Budget("synthesis window"))?;
				dispatched = Some((offset, end));
				let certificate = crate::generator::generate_checked(
					client,
					&target,
					epsilon_per_rotation,
					request_seed,
					limits,
				)?;
				let SemanticOperation::Gate {
					targets, controls, ..
				} = &occurrence.operation
				else {
					return Err(Error::NotUnitary.into());
				};
				let interface = occurrence.operation.qubits().collect::<Vec<_>>();
				let added_controls = positional_controls(controls)?;
				let lifted = quest_math::lift_controlled_rotation(
					&certificate,
					interface.len(),
					0,
					&added_controls,
					limits,
				)?;
				admit_output(
					output.len(),
					lifted.sequence().operations.len(),
					source.limits().max_operations,
				)?;
				let (replacement, provenance) = replacement(
					lifted.sequence(),
					&interface,
					std::slice::from_ref(occurrence),
					&mut budget,
					&mut graph,
				)?;
				output.extend(replacement);
				if let Some(bound) = &mut report.operator_error_bound {
					*bound = std::ops::Add::add(&*bound, &epsilon);
				}
				report.rotations.push(RotationCertificate {
					occurrence: occurrence.id,
					input: occurrence.provenance,
					provenance,
					targets: targets.clone(),
					controls: controls.clone(),
					seed: request_seed,
					certificate,
				});
			} else {
				admit_output(output.len(), 1, source.limits().max_operations)?;
				budget.charge(1)?;
				output.push(occurrence.clone());
			}
		}
		for certificate in &report.rotations {
			let evidence = crate::CompilationEvidence {
				version: 3,
				scope: crate::EvidenceScope::HistoricalLocalCertificate,
				location: crate::EvidenceLocation::Finite {
					occurrence: certificate.occurrence.into(),
					targets: certificate
						.targets
						.iter()
						.copied()
						.map(Into::into)
						.collect(),
					controls: certificate
						.controls
						.iter()
						.copied()
						.map(Into::into)
						.collect(),
					outputs: output
						.iter()
						.filter(|o| o.provenance == certificate.provenance)
						.map(|o| o.id.into())
						.collect(),
					input: source.snapshot_id(),
					output: certificate.provenance,
				},
				algorithm: client.algorithm().into(),
				seed: certificate.seed,
				target: certificate.certificate.target().clone(),
				candidate: certificate.certificate.candidate().clone(),
				epsilon_bits: epsilon_per_rotation.to_bits(),
				limits,
			};
			graph.append_evidence(Arc::new(evidence), budget.remaining)?;
		}
		report.after_operations = output.len();
		report.provenance = budget.finish(graph)?;
		if report.rotations.is_empty() {
			report.operator_error_bound = None;
			return Ok((source, report));
		}
		let kind = if report.operator_error_bound.is_some() {
			crate::PassClaim::GlobalCertified
		} else {
			crate::PassClaim::LocalCertified
		};
		let (program, claim) =
			crate::optimize::publish_region(&source, output, &report.provenance, kind)?;
		report.claim = claim;
		Ok((program, report))
	})();
	match result {
		Ok((region, report)) => Ok(super::TrackedOutput {
			region,
			report,
			dispatched,
			local_work: 0,
		}),
		Err(error) => Err(super::TrackedFailure {
			error,
			dispatched,
			local_work: 0,
		}),
	}
}

#[cfg(not(feature = "workers"))]
#[expect(
	clippy::too_many_lines,
	reason = "Generation, admission and publication remain atomic"
)]
fn synthesize_rotations_inner(
	source: QuantumRegion,
	client: &impl crate::RotationGenerator,
	epsilon_per_rotation: f64,
	seed: u64,
	limits: Limits,
) -> Result<(QuantumRegion, SynthesisReport), WorkerError> {
	if !epsilon_per_rotation.is_finite()
		|| epsilon_per_rotation <= 0.0
		|| epsilon_per_rotation >= 1.0
	{
		return Err(WorkerError::Budget("rotation tolerance"));
	}
	if !source.explicit_edges().is_empty() {
		return Err(WorkerError::Ordering);
	}
	let mut report = SynthesisReport {
		claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Region(
			source.snapshot_id(),
		)),
		rotations: Vec::new(),
		operator_error_bound: source
			.occurrences()
			.iter()
			.all(|o| o.operation.exact_unitary())
			.then(|| RBig::from(0)),
		provenance: Arc::clone(source.provenance_arc()),
		before_operations: source.occurrences().len(),
		after_operations: 0,
	};
	let epsilon = quest_math::dyadic_from_bits(epsilon_per_rotation.to_bits(), limits)?;
	let mut budget = ProvenanceBudget::new(limits);
	let mut graph = budget.edit(&source)?;
	let mut output = Vec::new();
	for (_offset, occurrence) in source.occurrences().iter().enumerate() {
		if let Some(target) = rotation(&occurrence.operation, limits)? {
			if report.rotations.len() >= 32 {
				return Err(WorkerError::Budget("synthesis requests"));
			}
			let request_seed = seed
				.checked_add(
					u64::try_from(report.rotations.len())
						.map_err(|_| WorkerError::Budget("seed"))?,
				)
				.ok_or(WorkerError::Budget("seed"))?;
			let certificate = crate::generator::generate_checked(
				client,
				&target,
				epsilon_per_rotation,
				request_seed,
				limits,
			)?;
			let SemanticOperation::Gate {
				targets, controls, ..
			} = &occurrence.operation
			else {
				return Err(Error::NotUnitary.into());
			};
			let interface = occurrence.operation.qubits().collect::<Vec<_>>();
			let added_controls = positional_controls(controls)?;
			let lifted = quest_math::lift_controlled_rotation(
				&certificate,
				interface.len(),
				0,
				&added_controls,
				limits,
			)?;
			admit_output(
				output.len(),
				lifted.sequence().operations.len(),
				source.limits().max_operations,
			)?;
			let (replacement, provenance) = replacement(
				lifted.sequence(),
				&interface,
				std::slice::from_ref(occurrence),
				&mut budget,
				&mut graph,
			)?;
			output.extend(replacement);
			if let Some(bound) = &mut report.operator_error_bound {
				*bound = std::ops::Add::add(&*bound, &epsilon);
			}
			report.rotations.push(RotationCertificate {
				occurrence: occurrence.id,
				input: occurrence.provenance,
				provenance,
				targets: targets.clone(),
				controls: controls.clone(),
				seed: request_seed,
				certificate,
			});
		} else {
			admit_output(output.len(), 1, source.limits().max_operations)?;
			budget.charge(1)?;
			output.push(occurrence.clone());
		}
	}
	for certificate in &report.rotations {
		let evidence = crate::CompilationEvidence {
			version: 3,
			scope: crate::EvidenceScope::HistoricalLocalCertificate,
			location: crate::EvidenceLocation::Finite {
				occurrence: certificate.occurrence.into(),
				targets: certificate
					.targets
					.iter()
					.copied()
					.map(Into::into)
					.collect(),
				controls: certificate
					.controls
					.iter()
					.copied()
					.map(Into::into)
					.collect(),
				outputs: output
					.iter()
					.filter(|o| o.provenance == certificate.provenance)
					.map(|o| o.id.into())
					.collect(),
				input: source.snapshot_id(),
				output: certificate.provenance,
			},
			algorithm: client.algorithm().into(),
			seed: certificate.seed,
			target: certificate.certificate.target().clone(),
			candidate: certificate.certificate.candidate().clone(),
			epsilon_bits: epsilon_per_rotation.to_bits(),
			limits,
		};
		graph.append_evidence(Arc::new(evidence), budget.remaining)?;
	}
	report.after_operations = output.len();
	report.provenance = budget.finish(graph)?;
	if report.rotations.is_empty() {
		report.operator_error_bound = None;
		return Ok((source, report));
	}
	let kind = if report.operator_error_bound.is_some() {
		crate::PassClaim::GlobalCertified
	} else {
		crate::PassClaim::LocalCertified
	};
	let (program, claim) =
		crate::optimize::publish_region(&source, output, &report.provenance, kind)?;
	report.claim = claim;
	Ok((program, report))
}
