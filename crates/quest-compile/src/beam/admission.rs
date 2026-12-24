//! Checked reservation, approximation allowance and evidence-aware deduplication.
use super::ownership::{Candidate, reserve_candidate, same_evidence};
use super::scoring::budget_stop;
#[cfg(feature = "workers")]
use super::worker::{WorkerContext, admitted_epsilon};
#[cfg(feature = "workers")]
use crate::{ApproximationMode, BeamReport, BudgetCategory, OptimizationOptions, RBig};
use crate::{
	BoundRegion, BudgetLease, BudgetLedger, DependencyKind, Error, ExpansionLimits, Operation,
	QuantumRegion, Result, StopReason, WorkAllowance,
};
#[cfg(feature = "workers")]
use dashu_base::BitTest;
use quest_language::quantum::model::SemanticOperation;
use std::collections::BTreeMap;

/// Pass-local reservation paired with the aggregate work remaining at entry.
pub(super) struct LocalReservation {
	pub(super) lease: BudgetLease,
	pub(super) work: WorkAllowance,
	pub(super) maximum: u64,
	pub(super) remaining: u64,
}

pub(super) enum ReservationOutcome<T> {
	Admitted(T),
	Stopped(StopReason),
}

pub(super) fn reserve_local(
	parent: &QuantumRegion,
	ledger: &BudgetLedger,
	work_ceiling: u64,
) -> Result<ReservationOutcome<LocalReservation>> {
	let lease = match reserve_candidate(parent, ledger) {
		Ok(value) => value,
		Err(error) => return Ok(ReservationOutcome::Stopped(budget_stop(error)?)),
	};
	let (remaining, _) = ledger.remaining()?;
	let maximum = remaining.min(work_ceiling);
	if maximum == 0 {
		return Ok(ReservationOutcome::Stopped(StopReason::WorkLimit));
	}
	let work = ledger.reserve_work_allowance(maximum)?;
	Ok(ReservationOutcome::Admitted(LocalReservation {
		lease,
		work,
		maximum,
		remaining,
	}))
}

/// Reserve candidate, proof storage, optional work allowance and seed before
/// calling any worker pass.
#[cfg(feature = "workers")]
#[derive(Clone, Copy)]
pub(super) enum WorkerWork {
	Fixed(u64),
	Allowance(u64),
}

#[cfg(feature = "workers")]
pub(super) struct WorkerReservation {
	pub(super) lease: BudgetLease,
	pub(super) proof: BudgetLease,
	pub(super) work: Option<WorkAllowance>,
	pub(super) maximum: u64,
	pub(super) seed: u64,
}

#[cfg(feature = "workers")]
pub(super) fn reserve_worker(
	parent: &QuantumRegion,
	ledger: &BudgetLedger,
	work_mode: WorkerWork,
	proof_bytes: usize,
	worker_seed: u64,
	worker_requests: usize,
	storage_label: &'static str,
) -> Result<ReservationOutcome<WorkerReservation>> {
	let lease = match reserve_candidate(parent, ledger) {
		Ok(value) => value,
		Err(error) => return Ok(ReservationOutcome::Stopped(budget_stop(error)?)),
	};
	let (remaining_work, remaining_bytes) = ledger.remaining()?;
	let proof_bytes_u64 = u64::try_from(proof_bytes).map_err(|_| Error::Budget(storage_label))?;
	let (work, proof, maximum) = match work_mode {
		WorkerWork::Fixed(required) => {
			if remaining_work < required {
				return Ok(ReservationOutcome::Stopped(StopReason::WorkLimit));
			}
			if remaining_bytes < proof_bytes_u64 {
				return Ok(ReservationOutcome::Stopped(StopReason::StorageLimit));
			}
			let proof = match ledger.reserve(BudgetCategory::Worker, required, proof_bytes_u64) {
				Ok(value) => value,
				Err(error) => return Ok(ReservationOutcome::Stopped(budget_stop(error)?)),
			};
			(None, proof, required)
		}
		WorkerWork::Allowance(ceiling) => {
			let maximum = remaining_work.min(ceiling);
			if maximum == 0 {
				return Ok(ReservationOutcome::Stopped(StopReason::WorkLimit));
			}
			if remaining_bytes < proof_bytes_u64 {
				return Ok(ReservationOutcome::Stopped(StopReason::StorageLimit));
			}
			let work = ledger.reserve_work_allowance(maximum)?;
			let proof = ledger.reserve(BudgetCategory::Worker, 0, proof_bytes_u64)?;
			(Some(work), proof, maximum)
		}
	};
	let seed = worker_seed
		.checked_add(u64::try_from(worker_requests).map_err(|_| Error::Budget("beam worker seed"))?)
		.ok_or(Error::Budget("beam worker seed"))?;
	Ok(ReservationOutcome::Admitted(WorkerReservation {
		lease,
		proof,
		work,
		maximum,
		seed,
	}))
}

#[cfg(feature = "workers")]
pub(super) struct ApproxAllowance {
	pub(super) epsilon: f64,
	pub(super) next_error: RBig,
	pub(super) arithmetic: BudgetLease,
}

#[cfg(feature = "workers")]
pub(super) enum ApproxAdmission {
	Admitted(ApproxAllowance),
	Skip,
	Stopped(StopReason),
}

#[cfg(feature = "workers")]
pub(super) fn reserve_approx_allowance(
	parent: &Candidate,
	config: &OptimizationOptions,
	count: usize,
	worker: WorkerContext<'_>,
	ledger: &BudgetLedger,
	report: &mut BeamReport,
) -> Result<ApproxAdmission> {
	let budget = match config.approximation() {
		ApproximationMode::Local(value) | ApproximationMode::Global(value) => value.value(),
		ApproximationMode::Disabled => return Ok(ApproxAdmission::Skip),
	};
	if matches!(config.approximation(), ApproximationMode::Global(_))
		&& !parent
			.source
			.occurrences()
			.iter()
			.all(|item| item.operation.exact_unitary())
	{
		return Ok(ApproxAdmission::Skip);
	}
	let Some(spent) = parent.error_bound.as_ref() else {
		return Ok(ApproxAdmission::Skip);
	};
	let arithmetic = match ledger.reserve(BudgetCategory::Verification, 100_000, 1024 * 1024) {
		Ok(value) => value,
		Err(error) => return Ok(ApproxAdmission::Stopped(budget_stop(error)?)),
	};
	let Some((epsilon, exact_epsilon)) = admitted_epsilon(budget, spent, count, worker.limits)?
	else {
		return Ok(ApproxAdmission::Skip);
	};
	let next_error = std::ops::Add::add(spent, &exact_epsilon);
	if next_error.numerator().bit_len() > 16_384 || next_error.denominator().bit_len() > 16_384 {
		report.generator_budget_exhaustions = report
			.generator_budget_exhaustions
			.checked_add(1)
			.ok_or(Error::Budget("beam approximation reports"))?;
		return Ok(ApproxAdmission::Skip);
	}
	Ok(ApproxAdmission::Admitted(ApproxAllowance {
		epsilon,
		next_error,
		arithmetic,
	}))
}

pub(super) fn is_duplicate_ideal(
	pool: &[Candidate],
	parent_evidence: &Candidate,
	candidate: &QuantumRegion,
	ledger: &BudgetLedger,
) -> Result<bool> {
	pool.iter().try_fold(false, |found, item| {
		if found {
			Ok(true)
		} else if same_evidence(item, parent_evidence) {
			same_candidate(&item.source, candidate, ledger)
		} else {
			Ok(false)
		}
	})
}

pub(super) fn is_duplicate_bound(
	pool: &[Candidate],
	parent_evidence: &Candidate,
	candidate: &BoundRegion,
	ledger: &BudgetLedger,
) -> Result<bool> {
	pool.iter().try_fold(false, |found, item| {
		if found {
			Ok(true)
		} else if same_evidence(item, parent_evidence) {
			same_bound(&item.bound, candidate, ledger)
		} else {
			Ok(false)
		}
	})
}

fn operation_equivalent(left: &SemanticOperation, right: &SemanticOperation) -> Result<bool> {
	match (left, right) {
		(
			SemanticOperation::Gate {
				gate: a,
				targets: at,
				controls: ac,
			},
			SemanticOperation::Gate {
				gate: b,
				targets: bt,
				controls: bc,
			},
		) => Ok(at == bt && ac == bc && a.equivalent_checked(b)?),
		(
			SemanticOperation::GlobalPhase {
				angle: a,
				controls: ac,
			},
			SemanticOperation::GlobalPhase {
				angle: b,
				controls: bc,
			},
		) => Ok(ac == bc && a.equivalent_checked(b)?),
		_ => Ok(false),
	}
}

/// Equality requires matching source obligations as well as execution semantics.
/// Distinct opaque/effect occurrences conservatively remain distinct.
fn same_candidate(a: &QuantumRegion, b: &QuantumRegion, ledger: &BudgetLedger) -> Result<bool> {
	if a.occurrences().len() != b.occurrences().len() || a.explicit_edges() != b.explicit_edges() {
		return Ok(false);
	}
	let mut work = 0u64;
	let mut bytes = 0u64;
	for program in [a, b] {
		let graph = program.provenance();
		let nodes =
			u64::try_from(graph.node_count()).map_err(|_| Error::Budget("beam comparison"))?;
		let edges =
			u64::try_from(graph.edge_count()).map_err(|_| Error::Budget("beam comparison"))?;
		let log = u64::from(nodes.checked_ilog2().unwrap_or(0))
			.checked_add(3)
			.ok_or(Error::Budget("beam comparison"))?;
		let per_root = nodes
			.checked_mul(log)
			.and_then(|n| n.checked_add(edges))
			.ok_or(Error::Budget("beam comparison"))?;
		let count = u64::try_from(program.occurrences().len())
			.map_err(|_| Error::Budget("beam comparison"))?;
		work = work
			.checked_add(
				per_root
					.checked_mul(count)
					.ok_or(Error::Budget("beam comparison"))?,
			)
			.ok_or(Error::Budget("beam comparison"))?;
		bytes = bytes
			.checked_add(
				nodes
					.checked_mul(64)
					.ok_or(Error::Budget("beam comparison"))?,
			)
			.ok_or(Error::Budget("beam comparison"))?;
		for occurrence in program.occurrences() {
			let source_work = occurrence.operation.equivalence_work_estimate()?;
			work = work
				.checked_add(source_work)
				.ok_or(Error::Budget("beam comparison"))?;
			bytes = bytes
				.checked_add(
					source_work
						.checked_mul(32)
						.ok_or(Error::Budget("beam comparison"))?,
				)
				.ok_or(Error::Budget("beam comparison"))?;
		}
	}
	let _allowance = ledger.reserve(crate::BudgetCategory::Verification, work, bytes)?;
	for (left, right) in a.occurrences().iter().zip(b.occurrences()) {
		if !operation_equivalent(&left.operation, &right.operation)? {
			return Ok(false);
		}
		let al = a
			.provenance()
			.source_leaves(left.provenance, ExpansionLimits::default())?;
		let bl = b
			.provenance()
			.source_leaves(right.provenance, ExpansionLimits::default())?;
		if al != bl {
			return Ok(false);
		}
	}
	Ok(true)
}

fn bound_operation_equivalent(a: &Operation, b: &Operation) -> bool {
	match (a, b) {
		(
			Operation::Gate {
				gate: ag,
				targets: at,
				controls: ac,
			},
			Operation::Gate {
				gate: bg,
				targets: bt,
				controls: bc,
			},
		) => ag == bg && at == bt && ac == bc,
		(
			Operation::GlobalPhase {
				radians: ar,
				controls: ac,
			},
			Operation::GlobalPhase {
				radians: br,
				controls: bc,
			},
		) => ar.to_bits() == br.to_bits() && ac == bc,
		_ => false,
	}
}

fn edge_positions(bound: &BoundRegion) -> Result<Vec<(usize, usize, u8)>> {
	let positions: BTreeMap<_, _> = bound
		.instructions()
		.iter()
		.enumerate()
		.map(|(index, instruction)| (instruction.id(), index))
		.collect();
	let mut edges = bound
		.dependencies()
		.iter()
		.map(|edge| {
			let before = *positions.get(&edge.before).ok_or(Error::InvalidId)?;
			let after = *positions.get(&edge.after).ok_or(Error::InvalidId)?;
			let kind = match edge.kind {
				DependencyKind::Quantum => 0,
				DependencyKind::Classical => 1,
				DependencyKind::Stochastic => 2,
				DependencyKind::Explicit => 3,
			};
			Ok((before, after, kind))
		})
		.collect::<Result<Vec<_>>>()?;
	edges.sort_unstable();
	Ok(edges)
}

fn same_bound(a: &BoundRegion, b: &BoundRegion, ledger: &BudgetLedger) -> Result<bool> {
	if a.instructions().len() != b.instructions().len()
		|| a.dependencies().len() != b.dependencies().len()
		|| a.binding_storage() != b.binding_storage()
		|| a.source_snapshot_id() != b.source_snapshot_id()
	{
		return Ok(false);
	}
	let count = a
		.instructions()
		.len()
		.checked_add(b.instructions().len())
		.and_then(|n| n.checked_add(a.dependencies().len()))
		.and_then(|n| n.checked_add(b.dependencies().len()))
		.ok_or(Error::Budget("beam bound comparison"))?;
	let nodes = a
		.provenance()
		.node_count()
		.checked_add(b.provenance().node_count())
		.ok_or(Error::Budget("beam bound comparison"))?;
	let work = count
		.checked_add(
			nodes
				.checked_mul(count.max(1))
				.ok_or(Error::Budget("beam bound comparison"))?,
		)
		.and_then(|n| n.checked_mul(32))
		.ok_or(Error::Budget("beam bound comparison"))?;
	let bytes = count
		.checked_add(nodes)
		.and_then(|n| n.checked_mul(128))
		.ok_or(Error::Budget("beam bound comparison"))?;
	let _allowance = ledger.reserve(
		crate::BudgetCategory::Verification,
		u64::try_from(work).map_err(|_| Error::Budget("beam bound comparison"))?,
		u64::try_from(bytes).map_err(|_| Error::Budget("beam bound comparison"))?,
	)?;
	if edge_positions(a)? != edge_positions(b)? {
		return Ok(false);
	}
	for (left, right) in a.instructions().iter().zip(b.instructions()) {
		if left.angle_targets() != right.angle_targets()
			|| !bound_operation_equivalent(left.operation(), right.operation())
		{
			return Ok(false);
		}
		if a.provenance()
			.source_leaves(left.provenance(), ExpansionLimits::default())?
			!= b.provenance()
				.source_leaves(right.provenance(), ExpansionLimits::default())?
		{
			return Ok(false);
		}
	}
	Ok(true)
}
