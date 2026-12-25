//! Exact region ZX candidate pass and window extraction.
#[cfg(feature = "workers")]
use super::{ProvenanceBudget, WorkerError, admit_output, candidate_replacement, replacement};
#[cfg(feature = "workers")]
use crate::optimizer::Client;
#[cfg(feature = "workers")]
use crate::{Angle, ControlState, Error, Gate, QuantumRegion};
use crate::{ProvenanceGraph, ProvenanceId, QubitId};
#[cfg(feature = "workers")]
use dashu_base::BitTest;
#[cfg(feature = "workers")]
use quest_language::quantum::model::{Occurrence, SemanticOperation};
use quest_math::ExactCertificate;
#[cfg(feature = "workers")]
use quest_math::{Limits, Sequence};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ExactRegionCertificate {
	pub occurrences: Vec<ProvenanceId>,
	pub provenance: ProvenanceId,
	pub interface: Vec<QubitId>,
	pub seed: u64,
	pub certificate: ExactCertificate,
}
#[derive(Debug, Clone)]
pub struct SkippedCandidate {
	pub occurrences: Vec<ProvenanceId>,
	pub reason: String,
}
#[derive(Debug, Clone)]
pub struct ZxReport {
	claim: crate::ScopedClaim,
	pub provenance: Arc<ProvenanceGraph>,
	pub accepted: Vec<ExactRegionCertificate>,
	pub skipped: Vec<SkippedCandidate>,
	pub before_operations: usize,
	pub after_operations: usize,
	/// Original occurrence offsets of the selected beam candidate region.
	pub candidate_window: Option<(usize, usize)>,
}
impl ZxReport {
	#[cfg(feature = "workers")]
	fn new(source: &QuantumRegion) -> Self {
		Self {
			claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Region(
				source.snapshot_id(),
			)),
			provenance: Arc::clone(source.provenance_arc()),
			before_operations: source.occurrences().len(),
			after_operations: source.occurrences().len(),
			accepted: Vec::new(),
			skipped: Vec::new(),
			candidate_window: None,
		}
	}

	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
}

#[cfg(feature = "workers")]
pub(super) fn quarter_turns(angle: &Angle) -> Option<usize> {
	let value = angle.rational_pi_identity()?;
	angle.evaluate(&std::collections::BTreeMap::new()).ok()?;
	if value.numerator().bit_len() > 16_384 || value.denominator().bit_len() > 16_384 {
		return None;
	}
	let numerator = std::ops::Mul::mul(value.numerator(), 4u8);
	if std::ops::Rem::rem(&numerator, value.denominator()) != 0.into() {
		return None;
	}
	let quotient = std::ops::Div::div(numerator, value.denominator());
	let power: dashu_int::IBig = std::ops::Rem::rem(quotient, dashu_int::IBig::from(8));
	let power = if power.sign() == dashu_base::Sign::Negative {
		std::ops::Add::add(power, 8u8)
	} else {
		power
	};
	usize::try_from(power).ok()
}
#[cfg(feature = "workers")]
fn quantum_sequence(operations: &[Occurrence], interface: &[QubitId]) -> Option<Sequence> {
	let mut output = Vec::new();
	for occurrence in operations {
		let (gate, repeat, targets, controls) = match &occurrence.operation {
			SemanticOperation::Gate {
				gate,
				targets,
				controls,
			} => {
				let (gate, repeat) = match gate {
					Gate::Id => (quest_math::Gate::X, 0),
					Gate::H => (quest_math::Gate::H, 1),
					Gate::X => (quest_math::Gate::X, 1),
					Gate::Y => (quest_math::Gate::Y, 1),
					Gate::Z => (quest_math::Gate::Z, 1),
					Gate::S => (quest_math::Gate::S, 1),
					Gate::Sdg => (quest_math::Gate::Sdg, 1),
					Gate::T => (quest_math::Gate::T, 1),
					Gate::Tdg => (quest_math::Gate::Tdg, 1),
					Gate::Swap => (quest_math::Gate::Swap, 1),
					Gate::Phase(angle) => (quest_math::Gate::T, quarter_turns(angle)?),
					_ => return None,
				};
				(gate, repeat, targets.as_ref(), controls.as_ref())
			}
			SemanticOperation::GlobalPhase { angle, controls } => (
				quest_math::Gate::W,
				quarter_turns(angle)?,
				[].as_slice(),
				controls.as_ref(),
			),
			_ => return None,
		};
		let targets = targets
			.iter()
			.map(|q| interface.iter().position(|wire| wire == q))
			.collect::<Option<Vec<_>>>()?;
		let controls = controls
			.iter()
			.map(|c| {
				Some(quest_math::Control {
					qubit: interface.iter().position(|q| *q == c.qubit())?,
					positive: c.state() == ControlState::One,
				})
			})
			.collect::<Option<Vec<_>>>()?;
		if output.len().checked_add(repeat)? > 128 {
			return None;
		}
		for _ in 0..repeat {
			output.push(quest_math::Operation {
				gate,
				targets: targets.clone(),
				controls: controls.clone(),
			});
		}
	}
	Some(Sequence {
		qubits: interface.len(),
		operations: output,
	})
}
#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam MITM adapter"
)]
pub(crate) struct QuantumWindow {
	pub(crate) end: usize,
	pub(crate) interface: Vec<QubitId>,
	pub(crate) sequence: Option<Sequence>,
}
/// # Errors
/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam MITM adapter"
)]
pub(crate) fn quantum_window(
	occurrences: &[Occurrence],
	offset: usize,
	limits: Limits,
) -> Result<QuantumWindow, WorkerError> {
	let mut end = offset;
	let mut interface = Vec::new();
	let mut sequence = None;
	for operation in occurrences.iter().skip(offset).take(128) {
		let mut candidate_interface = interface.clone();
		for qubit in operation.operation.qubits() {
			if !candidate_interface.contains(&qubit) {
				candidate_interface.push(qubit);
			}
		}
		if candidate_interface.len() > limits.qubits.min(4) {
			break;
		}
		let candidate_end = end
			.checked_add(1)
			.ok_or(WorkerError::Budget("region end"))?;
		let Some(candidate) = quantum_sequence(
			occurrences
				.get(offset..candidate_end)
				.ok_or(Error::InvalidId)?,
			&candidate_interface,
		) else {
			break;
		};
		interface = candidate_interface;
		sequence = Some(candidate);
		end = candidate_end;
	}
	Ok(QuantumWindow {
		end,
		interface,
		sequence,
	})
}
/// Compiler extension over shared semantic capabilities.
#[cfg(feature = "workers")]
pub trait ZxPasses: Sized {
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn zx_candidate(
		self,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
	) -> Result<(Self, ZxReport), WorkerError>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn zx_candidate_from(
		self,
		start_offset: usize,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
	) -> Result<(Self, ZxReport), WorkerError>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn zx_expanded_candidate_from(
		self,
		start_offset: usize,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
	) -> Result<(Self, ZxReport), WorkerError>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	#[expect(
		clippy::too_many_arguments,
		reason = "Candidate requests carry separate input, output, proof and process bounds"
	)]
	fn zx_candidate_from_mode(
		self,
		start_offset: usize,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
		expanded: bool,
	) -> Result<(Self, ZxReport), WorkerError>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn optimize_zx(
		self,
		client: &Client,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, ZxReport), WorkerError>;
}
#[cfg(feature = "workers")]
impl ZxPasses for QuantumRegion {
	/// Produce one exact certified ZX region candidate for beam scoring.
	/// An unsupported operation is a fence; a worker/admission error propagates.
	/// Candidate length may grow within the supplied whole-program output cap.
	/// # Errors
	/// Rejects invalid ordering, exhausted budgets, worker failures, or failed certificates.
	fn zx_candidate(
		self,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
	) -> Result<(Self, ZxReport), WorkerError> {
		self.zx_candidate_from(0, client, seed, limits, max_requests, max_output_operations)
	}
	/// Generate the first independently certified region at or after `start_offset`.
	/// Each successful call uses one worker request and records the selected span.
	/// # Errors
	/// Rejects an invalid offset, ordering, budget, worker error, or failed certificate.
	fn zx_candidate_from(
		self,
		start_offset: usize,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
	) -> Result<(Self, ZxReport), WorkerError> {
		self.zx_candidate_from_mode(
			start_offset,
			client,
			seed,
			limits,
			max_requests,
			max_output_operations,
			false,
		)
	}
	/// Generate the independently certified expanded ZX candidate from the
	/// first eligible region at or after `start_offset`. Operation growth is
	/// allowed within `max_output_operations` for cost-based selection.
	/// # Errors
	/// Rejects an invalid offset, ordering, budget, worker error, or failed certificate.
	fn zx_expanded_candidate_from(
		self,
		start_offset: usize,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
	) -> Result<(Self, ZxReport), WorkerError> {
		self.zx_candidate_from_mode(
			start_offset,
			client,
			seed,
			limits,
			max_requests,
			max_output_operations,
			true,
		)
	}
	fn zx_candidate_from_mode(
		self,
		start_offset: usize,
		client: &Client,
		seed: u64,
		limits: Limits,
		max_requests: usize,
		max_output_operations: usize,
		expanded: bool,
	) -> Result<(Self, ZxReport), WorkerError> {
		zx_candidate_from_mode_tracked(
			self,
			start_offset,
			client,
			seed,
			limits,
			max_requests,
			max_output_operations,
			u64::MAX,
			expanded,
		)
		.map(|out| (out.region, out.report))
		.map_err(|failure| failure.error)
	}
	/// Optional bounded ZX regions. Failures and unprofitable candidates retain
	/// every original occurrence and are recorded as skipped. Each replacement
	/// requires complete exact matrix equality, including its recovered phase.
	/// Immediate provenance references, reports and retained history are bounded by
	/// the smaller of `limits.bytes` and 64 MiB across the invocation.
	/// # Errors
	/// Rejects internal resource arithmetic and graph reconstruction failures.
	fn optimize_zx(
		self,
		client: &Client,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, ZxReport), WorkerError> {
		let mut report = ZxReport::new(&self);
		if !self.explicit_edges().is_empty() || self.occurrences().len() > 16_384 {
			report.skipped.push(SkippedCandidate {
				occurrences: vec![],
				reason: "explicit ordering or program worker budget".into(),
			});
			return Ok((self, report));
		}
		let mut budget = ProvenanceBudget::new(limits);
		let mut graph = budget.edit(&self)?;
		let mut next = graph.next_occurrence();
		let mut output = Vec::new();
		output
			.try_reserve_exact(self.occurrences().len())
			.map_err(|_| WorkerError::Budget("output allocation"))?;
		let mut offset = 0usize;
		let mut requests = 0u64;
		while offset < self.occurrences().len() {
			let QuantumWindow {
				end,
				interface,
				sequence,
			} = quantum_window(self.occurrences(), offset, limits)?;
			if let Some(sequence) = sequence.filter(|_| requests < 32) {
				let region = self
					.occurrences()
					.get(offset..end)
					.ok_or(Error::InvalidId)?;
				let ids = budget.copy(region)?;
				let request_seed = seed
					.checked_add(requests)
					.ok_or(WorkerError::Budget("request seed"))?;
				requests = requests
					.checked_add(1)
					.ok_or(WorkerError::Budget("requests"))?;
				match client.optimize_zx(&sequence, request_seed, limits) {
					Ok(certificate) if certificate.candidate().operations.len() < region.len() => {
						let (replacement, provenance) = replacement(
							certificate.candidate(),
							&interface,
							region,
							&mut next,
							&mut budget,
							&mut graph,
						)?;
						output.extend(replacement);
						report.accepted.push(ExactRegionCertificate {
							occurrences: ids,
							provenance,
							interface,
							seed: request_seed,
							certificate,
						});
					}
					Ok(_) => {
						report.skipped.push(SkippedCandidate {
							occurrences: ids,
							reason: "candidate does not reduce logical operations".into(),
						});
						budget.charge(region.len())?;
						output.extend_from_slice(region);
					}
					Err(error) => {
						report.skipped.push(SkippedCandidate {
							occurrences: ids,
							reason: error.to_string(),
						});
						budget.charge(region.len())?;
						output.extend_from_slice(region);
					}
				}
				offset = end;
			} else {
				let occurrence = self.occurrences().get(offset).ok_or(Error::InvalidId)?;
				budget.charge(1)?;
				output.push(occurrence.clone());
				offset = offset
					.checked_add(1)
					.ok_or(WorkerError::Budget("region offset"))?;
			}
		}
		report.after_operations = output.len();
		report.provenance = budget.finish(graph, next)?;
		if report.accepted.is_empty() {
			return Ok((self, report));
		}
		let (program, claim) = crate::optimize::publish_region(
			&self,
			output,
			&report.provenance,
			crate::PassClaim::ExactReplayed,
		)?;
		report.claim = claim;
		Ok((program, report))
	}
}

#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Internal beam eligibility helper must not enter the public facade"
)]
pub(crate) fn has_zx_window(
	source: &QuantumRegion,
	start_offset: usize,
	limits: Limits,
) -> Result<bool, WorkerError> {
	if !source.explicit_edges().is_empty() {
		return Ok(false);
	}
	for offset in start_offset..source.occurrences().len() {
		if quantum_window(source.occurrences(), offset, limits)?
			.sequence
			.is_some()
		{
			return Ok(true);
		}
	}
	Ok(false)
}

#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	clippy::too_many_arguments,
	clippy::too_many_lines,
	reason = "Internal beam dispatch tracking helper must not enter the public facade and reports window and local probe work by value"
)]
pub(crate) fn zx_candidate_from_mode_tracked(
	source: QuantumRegion,
	start_offset: usize,
	client: &Client,
	seed: u64,
	limits: Limits,
	max_requests: usize,
	max_output_operations: usize,
	max_local_work: u64,
	expanded: bool,
) -> Result<super::TrackedOutput<ZxReport>, super::TrackedFailure> {
	let mut dispatched = None;
	let mut local_work = 0u64;
	let result = (|| -> Result<(QuantumRegion, ZxReport), WorkerError> {
		if start_offset > source.occurrences().len() {
			return Err(Error::InvalidId.into());
		}
		if !source.explicit_edges().is_empty() {
			return Err(WorkerError::Ordering);
		}
		if source.occurrences().len() > 16_384 || source.occurrences().len() > max_output_operations
		{
			return Err(WorkerError::Budget("candidate input/output operations"));
		}
		if max_requests == 0 {
			return Err(WorkerError::Budget("ZX candidate requests"));
		}
		let mut report = ZxReport::new(&source);
		let mut budget = ProvenanceBudget::new(limits);
		let mut graph = budget.edit(&source)?;
		let mut next = graph.next_occurrence();
		for offset in start_offset..source.occurrences().len() {
			let QuantumWindow {
				end,
				interface,
				sequence,
			} = quantum_window(source.occurrences(), offset, limits)?;
			let scanned = u64::try_from(end.saturating_sub(offset).max(1))
				.ok()
				.and_then(|count| count.checked_mul(128))
				.ok_or(WorkerError::Budget("ZX scan work"))?;
			let next_work = local_work
				.checked_add(scanned)
				.ok_or(WorkerError::Budget("ZX scan work"))?;
			if next_work > max_local_work {
				return Err(WorkerError::Budget("ZX scan work"));
			}
			local_work = next_work;
			let Some(sequence) = sequence else { continue };
			let region = source
				.occurrences()
				.get(offset..end)
				.ok_or(Error::InvalidId)?;
			dispatched = Some((offset, end));
			let certificate = if expanded {
				client.optimize_zx_expanded(&sequence, seed, limits)?
			} else {
				client.optimize_zx_baseline(&sequence, seed, limits)?
			};
			let outside = source
				.occurrences()
				.len()
				.checked_sub(region.len())
				.ok_or(WorkerError::Budget("candidate output operations"))?;
			admit_output(
				outside,
				certificate.candidate().operations.len(),
				max_output_operations.min(source.limits().max_operations),
			)?;
			let ids = budget.copy(region)?;
			let (replacement, provenance) = candidate_replacement(
				certificate.candidate(),
				&interface,
				region,
				&mut next,
				&mut budget,
				&mut graph,
			)?;
			let size = outside
				.checked_add(replacement.len())
				.ok_or(WorkerError::Budget("candidate output operations"))?;
			let mut output = Vec::new();
			output
				.try_reserve_exact(size)
				.map_err(|_| WorkerError::Budget("candidate allocation"))?;
			output.extend_from_slice(source.occurrences().get(..offset).ok_or(Error::InvalidId)?);
			output.extend(replacement);
			output.extend_from_slice(source.occurrences().get(end..).ok_or(Error::InvalidId)?);
			report.accepted.push(ExactRegionCertificate {
				occurrences: ids,
				provenance,
				interface,
				seed,
				certificate,
			});
			report.after_operations = output.len();
			report.candidate_window = Some((offset, end));
			report.provenance = budget.finish(graph, next)?;
			let (program, claim) = crate::optimize::publish_region(
				&source,
				output,
				&report.provenance,
				crate::PassClaim::ExactReplayed,
			)?;
			report.claim = claim;
			return Ok((program, report));
		}
		Ok((source, report))
	})();
	match result {
		Ok((region, report)) => Ok(super::TrackedOutput {
			region,
			report,
			dispatched,
			local_work,
		}),
		Err(error) => Err(super::TrackedFailure {
			error,
			dispatched,
			local_work,
		}),
	}
}

#[cfg(all(test, feature = "workers", target_os = "linux"))]
mod tests {
	use super::*;
	use crate::optimizer::WorkerLimits;
	use crate::{Gate, QuantumRegionBuilder};
	use googletest::prelude::*;

	#[gtest]
	fn zx_tracked_scan_enforces_local_work_allowance_without_clamping() -> googletest::Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		builder.gate(Gate::H, &[q], &[])?;
		builder.gate(Gate::X, &[q], &[])?;
		builder.gate(Gate::H, &[q], &[])?;
		let source = builder.finish()?;
		let client = Client::new("/nonexistent-quest-worker", WorkerLimits::default())?;
		// Scanning a 3-gate window charges 3 * 128 = 384 local work units.
		let err = zx_candidate_from_mode_tracked(
			source,
			0,
			&client,
			0,
			Limits::default(),
			1,
			64,
			383,
			false,
		);
		let Err(failure) = err else {
			return Err(Error::InvalidId.into());
		};
		expect_true!(matches!(failure.error, WorkerError::Budget("ZX scan work")));
		expect_eq!(failure.dispatched, None);
		expect_eq!(failure.local_work, 0);
		Ok(())
	}
}
