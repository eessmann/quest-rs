//! Worker admission, bounded hints, and retained independent certificates.
#[cfg(feature = "workers")]
use super::trace::{MAX_TRACE_TEXT_CHARS, bounded_text};
#[cfg(feature = "workers")]
use crate::{BeamMitmStatus, BeamReport, BudgetLease, Error, Gate, QuantumRegion, RBig, Result};
#[cfg(feature = "workers")]
use dashu_base::BitTest;
#[cfg(feature = "workers")]
use quest_language::quantum::model::SemanticOperation;
#[cfg(feature = "workers")]
use quest_optimizer_client::MitmResult;
#[cfg(feature = "workers")]
use std::sync::Arc;

#[cfg(feature = "workers")]
pub(super) fn mitm_status<T>(
	result: &MitmResult<T>,
	window: (usize, usize),
) -> Result<BeamMitmStatus> {
	Ok(match result {
		MitmResult::Candidate(_) => BeamMitmStatus::Candidate { window },
		MitmResult::NoCandidate { explored } => BeamMitmStatus::NoCandidate {
			explored: *explored,
		},
		MitmResult::Incomplete { reason, explored } => BeamMitmStatus::Incomplete {
			reason: bounded_text(reason)?,
			explored: *explored,
		},
		MitmResult::Exhausted { explored } => BeamMitmStatus::Exhausted {
			explored: *explored,
		},
		MitmResult::Unresolved {
			precision_bits,
			explored,
		} => BeamMitmStatus::Unresolved {
			precision_bits: *precision_bits,
			explored: *explored,
		},
	})
}

#[cfg(feature = "workers")]
pub(super) fn record_worker_decline(
	report: &mut BeamReport,
	code: &str,
	message: &str,
) -> Result<(String, String)> {
	report.worker_declines = report
		.worker_declines
		.checked_add(1)
		.ok_or(Error::Budget("beam worker declines"))?;
	let bounded_code = bounded_text(code)?;
	let bounded_message = bounded_text(message)?;
	let mut summary = String::new();
	summary
		.try_reserve_exact(const { MAX_TRACE_TEXT_CHARS * 4 })
		.map_err(|_| Error::Budget("beam worker report"))?;
	summary.extend(
		bounded_code
			.chars()
			.chain(": ".chars())
			.chain(bounded_message.chars())
			.take(MAX_TRACE_TEXT_CHARS),
	);
	report.worker_failures.push(summary);
	Ok((bounded_code, bounded_message))
}

#[cfg(feature = "workers")]
#[derive(Clone, Copy)]
pub(super) struct WorkerContext<'a> {
	pub(super) client: &'a quest_optimizer_client::Client,
	pub(super) seed: u64,
	pub(super) limits: quest_math::Limits,
}

#[cfg(feature = "workers")]
#[derive(Debug)]
pub(super) struct ExactHistory {
	pub(super) output: crate::BoundSnapshotId,
	pub(super) parent: Option<Arc<Self>>,
	pub(super) certificate: Arc<crate::ExactRegionCertificate>,
	pub(super) _proof_allowance: Arc<BudgetLease>,
}

#[cfg(feature = "workers")]
#[derive(Debug)]
pub(super) struct ApproxHistory {
	pub(super) output: crate::BoundSnapshotId,
	pub(super) parent: Option<Arc<Self>>,
	pub(super) certificate: ApproxEvidence,
	pub(super) _proof_allowance: Arc<BudgetLease>,
}

#[cfg(feature = "workers")]
#[derive(Debug)]
pub(super) enum ApproxEvidence {
	Synthesis(Arc<crate::RotationCertificate>),
	Mitm(Arc<crate::ApproxRegionCertificate>),
}

#[cfg(feature = "workers")]
pub(super) fn attach_exact_history(
	mut parent: Option<Arc<ExactHistory>>,
	output: crate::BoundSnapshotId,
	certificates: impl IntoIterator<Item = crate::ExactRegionCertificate>,
	proof: BudgetLease,
) -> Option<Arc<ExactHistory>> {
	let proof = Arc::new(proof);
	for certificate in certificates {
		parent = Some(Arc::new(ExactHistory {
			output,
			parent,
			certificate: Arc::new(certificate),
			_proof_allowance: Arc::clone(&proof),
		}));
	}
	parent
}

#[cfg(feature = "workers")]
pub(super) fn attach_approx_history(
	parent: Option<Arc<ApproxHistory>>,
	output: crate::BoundSnapshotId,
	evidence: ApproxEvidence,
	proof: BudgetLease,
) -> Arc<ApproxHistory> {
	Arc::new(ApproxHistory {
		output,
		parent,
		certificate: evidence,
		_proof_allowance: Arc::new(proof),
	})
}

#[cfg(feature = "workers")]
#[expect(
	clippy::too_many_arguments,
	reason = "Tracked ZX generation reports both actual dispatch window and local probe work"
)]
pub(super) fn zx_generation(
	source: &QuantumRegion,
	offset: usize,
	expanded: bool,
	worker: WorkerContext<'_>,
	seed: u64,
	max_output: usize,
	max_local_work: u64,
	dispatched: &mut Option<(usize, usize)>,
	local_work: &mut u64,
) -> std::result::Result<(QuantumRegion, crate::ZxReport), crate::WorkerError> {
	crate::workers::zx_candidate_from_mode_tracked(
		source.clone(),
		offset,
		worker.client,
		seed,
		worker.limits,
		1,
		max_output,
		max_local_work,
		expanded,
		dispatched,
		local_work,
	)
}

#[cfg(feature = "workers")]
pub(super) fn rotation_count(source: &QuantumRegion) -> usize {
	source
		.occurrences()
		.iter()
		.filter(|item| {
			matches!(
				&item.operation,
				SemanticOperation::Gate {
					gate: Gate::Rx(_) | Gate::Ry(_) | Gate::Rz(_),
					..
				}
			)
		})
		.count()
}

#[cfg(feature = "workers")]
pub(super) fn single_rotation_offset(source: &QuantumRegion) -> Option<usize> {
	let mut found = None;
	for (index, item) in source.occurrences().iter().enumerate() {
		if matches!(
			&item.operation,
			SemanticOperation::Gate {
				gate: Gate::Rx(_) | Gate::Ry(_) | Gate::Rz(_),
				..
			}
		) {
			if found.is_some() {
				return None;
			}
			found = Some(index);
		}
	}
	found
}

#[cfg(feature = "workers")]
pub(super) fn exact_mitm_hint(source: &QuantumRegion) -> bool {
	source.occurrences().iter().any(|item| {
		matches!(
			&item.operation,
			SemanticOperation::Gate {
				gate: Gate::H
					| Gate::X
					| Gate::Y
					| Gate::Z
					| Gate::S
					| Gate::Sdg
					| Gate::T
					| Gate::Tdg
					| Gate::Swap
					| Gate::Phase(_),
				..
			} | SemanticOperation::GlobalPhase { .. }
		)
	})
}

#[cfg(feature = "workers")]
pub(super) fn admitted_epsilon(
	budget: &RBig,
	spent: &RBig,
	count: usize,
	limits: quest_math::Limits,
) -> Result<Option<(f64, RBig)>> {
	if count == 0 {
		return Ok(None);
	}
	let remaining = std::ops::Sub::sub(budget.clone(), spent.clone());
	if remaining <= RBig::ZERO {
		return Ok(None);
	}
	let per = std::ops::Div::div(remaining, RBig::from(dashu_int::IBig::from(count)));
	// numerator >= 2^(nbits-1), denominator < 2^dbits; this power of two
	// lies strictly below the rational allowance without floating conversion.
	let exponent = i64::try_from(per.numerator().bit_len())
		.and_then(|numerator| {
			i64::try_from(per.denominator().bit_len())
				.map(|denominator| numerator.saturating_sub(denominator).saturating_sub(2))
		})
		.map_err(|_| Error::Budget("beam approximation precision"))?;
	let bits = if exponent >= -1 {
		0.5f64.to_bits()
	} else if exponent < -1074 {
		return Ok(None);
	} else if exponent >= -1022 {
		u64::try_from(
			exponent
				.checked_add(1023)
				.ok_or(Error::Budget("beam approximation precision"))?,
		)
		.map_err(|_| Error::Budget("beam approximation precision"))?
		.checked_shl(52)
		.ok_or(Error::Budget("beam approximation precision"))?
	} else {
		1u64.checked_shl(
			u32::try_from(
				exponent
					.checked_add(1074)
					.ok_or(Error::Budget("beam approximation precision"))?,
			)
			.map_err(|_| Error::Budget("beam approximation precision"))?,
		)
		.ok_or(Error::Budget("beam approximation precision"))?
	};
	let epsilon = f64::from_bits(bits);
	let exact = quest_math::dyadic_from_bits(bits, limits)
		.map_err(|_| Error::Budget("beam approximation precision"))?;
	if exact > per {
		return Err(Error::Budget("beam approximation rounding"));
	}
	Ok(Some((epsilon, exact)))
}
