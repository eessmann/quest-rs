//! Single private owner of finite beam search admission, selection and publication.
use super::BeamRun;
use super::adapter::bound_as_ideal;
#[cfg(feature = "workers")]
use super::admission::{ApproxAdmission, WorkerWork, reserve_approx_allowance, reserve_worker};
use super::admission::{ReservationOutcome, is_duplicate_bound, is_duplicate_ideal, reserve_local};
use super::ownership::{Candidate, frontier};
#[cfg(feature = "workers")]
use super::path::certified_kind;
use super::proposal::{LocalGenerator, Proposal};
use super::scoring::{
	Selection, budget_stop, forecast_stop, precedes, score_candidate, score_generated,
	terminal_stop,
};
#[cfg(feature = "workers")]
use super::worker::{
	ApproxEvidence, WorkerContext, attach_approx_history, attach_exact_history, exact_mitm_hint,
	mitm_status, record_worker_decline, rotation_count, zx_generation,
};
#[cfg(feature = "workers")]
use crate::RBig;
#[cfg(feature = "workers")]
use crate::{
	ApproximateBeamPasses, ApproximationMode, BudgetCategory, MeetInTheMiddlePasses,
	RotationSynthesisPasses,
};
use crate::{
	BeamOptions, BeamReport, BoundParityPasses, BoundRegion, BudgetLease, BudgetLedger,
	CompilerError, Error, LinearOptions, OptimizationOptions, OptimizerInput, OptimizerSnapshot,
	ParameterId, ParityOptions, PassClaim, QuantumRegion, Result, StopReason, TerminalStatus,
};
#[cfg(feature = "workers")]
use quest_optimizer_client::MitmResult;
#[cfg(feature = "workers")]
use std::sync::Arc;

type CompilerResult<T> = std::result::Result<T, CompilerError>;

enum Flow {
	Continue,
	StopParent,
	StopSearch,
}

#[cfg(feature = "workers")]
#[derive(Clone, Copy)]
enum MitmFamily {
	Exact,
	Approx,
}

#[cfg(feature = "workers")]
enum AttachedEvidence {
	None,
	Exact {
		certificates: Vec<crate::ExactRegionCertificate>,
		proof: BudgetLease,
	},
	Rotation {
		certificate: crate::RotationCertificate,
		next_error: RBig,
		proof: BudgetLease,
		arithmetic: BudgetLease,
	},
	Approx {
		certificate: crate::ApproxRegionCertificate,
		next_error: RBig,
		proof: BudgetLease,
	},
}

/// Private owner of the original binding authority, candidate pool, report,
/// shared ledger, best selection, and final publication.
pub(super) struct SearchOwner<'a> {
	source: Box<QuantumRegion>,
	pool: Vec<Candidate>,
	report: BeamReport,
	selection: Selection<'a>,
	config: &'a OptimizationOptions,
	beam: BeamOptions,
	stop_reason: StopReason,
	#[cfg(feature = "workers")]
	worker: Option<WorkerContext<'a>>,
	#[cfg(feature = "workers")]
	worker_report_allowance: Option<BudgetLease>,
}

impl<'a> SearchOwner<'a> {
	pub(super) fn run_region(
		source: Box<QuantumRegion>,
		bound: BoundRegion,
		config: &'a OptimizationOptions,
		ledger: &'a BudgetLedger,
		beam: BeamOptions,
		mut report: BeamReport,
		#[cfg(feature = "workers")] worker: Option<WorkerContext<'a>>,
	) -> CompilerResult<BeamRun> {
		let root_lease = match frontier(&source, ledger) {
			Ok(value) => value,
			Err(error) => {
				return Ok(BeamRun {
					input: OptimizerInput::Region { source, bound },
					stop_reason: budget_stop(error)?,
					report,
					allowances: Vec::new(),
				});
			}
		};
		let mut original = match score_candidate(&bound, config, ledger) {
			Ok(value) => value,
			Err(error) => {
				return Ok(BeamRun {
					input: OptimizerInput::Region { source, bound },
					stop_reason: forecast_stop(error)?,
					report,
					allowances: Vec::new(),
				});
			}
		};
		if matches!(
			original.status,
			TerminalStatus::WorkLimit | TerminalStatus::StorageLimit
		) {
			report.fusion = original.fusion;
			let selected = original.terminal.unwrap_or(bound);
			report.select(
				[original.claim],
				OptimizerSnapshot::Bound(selected.snapshot_id()),
			)?;
			return Ok(BeamRun {
				input: OptimizerInput::Region {
					source,
					bound: selected,
				},
				stop_reason: terminal_stop(original.status),
				report,
				allowances: original.ownership.publication,
			});
		}
		#[cfg(feature = "workers")]
		let mut stop_reason = terminal_stop(original.status);
		#[cfg(not(feature = "workers"))]
		let stop_reason = terminal_stop(original.status);
		original.ownership.frontier = Some(root_lease);
		let pool = vec![Candidate {
			source: Box::new(source.as_ref().clone()),
			scored: original,
			bound,
			parent: None,
			expanded: false,
			bound_only: false,
			#[cfg(feature = "workers")]
			exact_history: None,
			#[cfg(feature = "workers")]
			approx_history: None,
			#[cfg(feature = "workers")]
			error_bound: Some(RBig::from(0)),
		}];
		#[cfg(feature = "workers")]
		let (worker, worker_report_allowance) = if worker.is_some() {
			let bytes = beam
				.workers()
				.checked_mul(2048)
				.ok_or(Error::Budget("beam worker report"))?;
			match ledger.reserve(
				BudgetCategory::Worker,
				0,
				u64::try_from(bytes).map_err(|_| Error::Budget("beam worker report"))?,
			) {
				Ok(value) => (worker, Some(value)),
				Err(error) => {
					stop_reason = budget_stop(error)?;
					(None, None)
				}
			}
		} else {
			(None, None)
		};
		let owner = Self {
			source,
			pool,
			report,
			selection: Selection {
				best: 0,
				target: config.target(),
				ledger,
			},
			config,
			beam,
			stop_reason,
			#[cfg(feature = "workers")]
			worker,
			#[cfg(feature = "workers")]
			worker_report_allowance,
		};
		owner.search()
	}

	fn search(mut self) -> CompilerResult<BeamRun> {
		'rounds: for round in 0..self.beam.rounds() {
			if self.report.generated >= self.beam.candidates() {
				break;
			}
			let Some(frontier) = self.ordered_frontier()? else {
				break;
			};
			if frontier.is_empty() {
				break;
			}
			self.report.rounds = round.checked_add(1).ok_or(Error::Budget("beam rounds"))?;
			for index in frontier {
				if matches!(self.expand_parent(index)?, Flow::StopSearch) {
					break 'rounds;
				}
			}
		}
		Ok(self.publish()?)
	}

	fn ordered_frontier(&mut self) -> Result<Option<Vec<usize>>> {
		let mut frontier: Vec<_> = self
			.pool
			.iter()
			.enumerate()
			.filter_map(|(index, candidate)| {
				(!candidate.expanded && !candidate.bound_only).then_some(index)
			})
			.collect();
		for index in 1..frontier.len() {
			let mut cursor = index;
			while cursor > 0 {
				let previous = cursor.checked_sub(1).ok_or(Error::Budget("beam order"))?;
				let current_id = *frontier.get(cursor).ok_or(Error::InvalidId)?;
				let previous_id = *frontier.get(previous).ok_or(Error::InvalidId)?;
				let ahead = match precedes(
					&self
						.pool
						.get(current_id)
						.ok_or(Error::InvalidId)?
						.scored
						.cost,
					&self
						.pool
						.get(previous_id)
						.ok_or(Error::InvalidId)?
						.scored
						.cost,
					self.config.target(),
					self.selection.ledger,
					&mut self.report.unscorable_comparisons,
				) {
					Ok(value) => value,
					Err(error) => {
						self.stop_reason = budget_stop(error)?;
						return Ok(None);
					}
				};
				if !ahead {
					break;
				}
				frontier.swap(cursor, previous);
				cursor = cursor.checked_sub(1).ok_or(Error::Budget("beam order"))?;
			}
		}
		frontier.truncate(self.beam.width());
		Ok(Some(frontier))
	}

	fn expand_parent(&mut self, index: usize) -> CompilerResult<Flow> {
		self.pool.get_mut(index).ok_or(Error::InvalidId)?.expanded = true;
		let pairs: Vec<_> = {
			let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
			parent
				.source
				.parameters()
				.filter_map(|(id, _)| {
					parent
						.bound
						.binding_storage()
						.get(&id)
						.map(|value| (id, *value))
				})
				.collect()
		};
		if matches!(self.run_local_generators(index, &pairs)?, Flow::StopSearch) {
			return Ok(Flow::StopSearch);
		}
		if matches!(self.run_bound_parity(index, &pairs)?, Flow::StopSearch) {
			return Ok(Flow::StopSearch);
		}
		#[cfg(feature = "workers")]
		if let Some(worker) = self.worker {
			if matches!(self.run_zx(index, &pairs, worker)?, Flow::StopSearch) {
				return Ok(Flow::StopSearch);
			}
			if matches!(
				self.run_exact_mitm(index, &pairs, worker)?,
				Flow::StopSearch
			) {
				return Ok(Flow::StopSearch);
			}
			if matches!(
				self.run_rotation_synthesis(index, &pairs, worker)?,
				Flow::StopSearch
			) {
				return Ok(Flow::StopSearch);
			}
			if matches!(
				self.run_approx_mitm(index, &pairs, worker)?,
				Flow::StopSearch
			) {
				return Ok(Flow::StopSearch);
			}
		}
		Ok(Flow::Continue)
	}

	fn bump_generated(&mut self) -> Result<()> {
		self.report.generated = self
			.report
			.generated
			.checked_add(1)
			.ok_or(Error::Budget("beam candidates"))?;
		Ok(())
	}

	fn bump_exhaustion(&mut self, label: &'static str) -> Result<()> {
		self.report.generator_budget_exhaustions = self
			.report
			.generator_budget_exhaustions
			.checked_add(1)
			.ok_or(Error::Budget(label))?;
		Ok(())
	}

	#[cfg(feature = "workers")]
	fn worker_slot_available(&mut self) -> bool {
		if self.report.generated >= self.beam.candidates() {
			return false;
		}
		if self.report.worker_requests >= self.beam.workers() {
			if self.stop_reason == StopReason::Complete {
				self.stop_reason = StopReason::WorkerLimit;
			}
			return false;
		}
		true
	}

	#[cfg(feature = "workers")]
	fn bump_worker_request(&mut self, label: &'static str) -> Result<()> {
		self.report.worker_requests = self
			.report
			.worker_requests
			.checked_add(1)
			.ok_or(Error::Budget(label))?;
		Ok(())
	}

	#[cfg(feature = "workers")]
	fn refund_worker_request(&mut self) -> Result<()> {
		self.report.worker_requests = self
			.report
			.worker_requests
			.checked_sub(1)
			.ok_or(Error::Budget("beam worker request refund"))?;
		Ok(())
	}

	#[cfg(feature = "workers")]
	fn classify_worker_error(&mut self, error: crate::WorkerError) -> CompilerResult<Flow> {
		match error {
			crate::WorkerError::Ordering => Ok(Flow::StopParent),
			crate::WorkerError::Budget(_) => {
				self.bump_exhaustion("beam generator reports")?;
				Ok(Flow::StopParent)
			}
			crate::WorkerError::Worker(quest_optimizer_client::Error::Candidate {
				code,
				message,
			}) => {
				record_worker_decline(&mut self.report, &code, &message)?;
				Ok(Flow::StopParent)
			}
			crate::WorkerError::Worker(quest_optimizer_client::Error::Timeout) => {
				self.stop_reason = StopReason::Timeout;
				Ok(Flow::StopSearch)
			}
			other => Err(CompilerError::from(other)),
		}
	}

	#[cfg(feature = "workers")]
	fn classify_zx_error(&mut self, error: crate::WorkerError) -> CompilerResult<Flow> {
		match error {
			crate::WorkerError::Ordering => Ok(Flow::StopParent),
			crate::WorkerError::Worker(quest_optimizer_client::Error::Candidate {
				code,
				message,
			}) => {
				self.bump_worker_request("beam worker requests")?;
				record_worker_decline(&mut self.report, &code, &message)?;
				Ok(Flow::StopParent)
			}
			crate::WorkerError::Worker(quest_optimizer_client::Error::Timeout) => {
				self.bump_worker_request("beam worker requests")?;
				self.stop_reason = StopReason::Timeout;
				Ok(Flow::StopSearch)
			}
			other => {
				self.bump_worker_request("beam worker requests")?;
				Err(CompilerError::from(other))
			}
		}
	}

	#[cfg(feature = "workers")]
	fn record_mitm_outcome<T>(
		&mut self,
		family: MitmFamily,
		outcome: MitmResult<T>,
		window: (usize, usize),
	) -> Option<T> {
		let status = mitm_status(&outcome, window);
		match family {
			MitmFamily::Exact => self.report.exact_mitm_statuses.push(status),
			MitmFamily::Approx => self.report.approx_mitm_statuses.push(status),
		}
		if matches!(
			outcome,
			MitmResult::Incomplete { .. }
				| MitmResult::Unresolved { .. }
				| MitmResult::Exhausted { .. }
		) && self.stop_reason == StopReason::Complete
		{
			self.stop_reason = StopReason::GeneratorLimit;
		}
		match outcome {
			MitmResult::Candidate(certificate) => Some(certificate),
			_ => None,
		}
	}

	#[cfg(feature = "workers")]
	fn parent_len(&self, index: usize) -> Result<usize> {
		Ok(self
			.pool
			.get(index)
			.ok_or(Error::InvalidId)?
			.source
			.schedule()
			.len())
	}

	fn run_local_generators(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
	) -> CompilerResult<Flow> {
		for generator in [
			LocalGenerator::Exact,
			LocalGenerator::Gaussian,
			LocalGenerator::Pmh,
			LocalGenerator::Parity(0),
		] {
			if self.report.generated >= self.beam.candidates() {
				break;
			}
			let (maximum_output, reservation) = {
				let parent = &self.pool.get(index).ok_or(Error::InvalidId)?.source;
				let maximum_output = max_output_for(
					parent.schedule().len(),
					parent.limits().max_operations,
					"beam output",
				)?;
				let reservation =
					reserve_local(parent, self.selection.ledger, generator.work_ceiling())?;
				(maximum_output, reservation)
			};
			let reservation = match reservation {
				ReservationOutcome::Admitted(value) => value,
				ReservationOutcome::Stopped(reason) => {
					self.stop_reason = reason;
					break;
				}
			};
			let parent = &self.pool.get(index).ok_or(Error::InvalidId)?.source;
			let result = generator.run(
				parent,
				usize::try_from(reservation.maximum).map_err(|_| Error::Budget("beam work"))?,
				maximum_output,
				usize::try_from(reservation.lease.bytes()).map_err(|_| Error::StorageLimit)?,
			);
			self.bump_generated()?;
			let (candidate, actual, kind) = match result {
				Ok(value) => value,
				Err(Error::WorkLimit) if reservation.maximum == reservation.remaining => {
					self.stop_reason = StopReason::WorkLimit;
					return Ok(Flow::StopSearch);
				}
				Err(Error::WorkLimit | Error::StorageLimit | Error::Budget(_)) => {
					self.bump_exhaustion("beam generator reports")?;
					continue;
				}
				Err(Error::Unsupported(_)) => continue,
				Err(error) => return Err(error.into()),
			};
			reservation
				.work
				.commit(u64::try_from(actual).map_err(|_| Error::Budget("beam work"))?)?;
			if kind == PassClaim::Unchanged {
				continue;
			}
			match self.admit_proposal(
				Proposal::LocalIdeal {
					parent: index,
					source: candidate,
					kind,
					lease: reservation.lease,
				},
				pairs,
			)? {
				Flow::Continue => (),
				Flow::StopParent => break,
				Flow::StopSearch => return Ok(Flow::StopSearch),
			}
		}
		Ok(Flow::Continue)
	}

	fn run_bound_parity(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
	) -> CompilerResult<Flow> {
		if self.report.generated >= self.beam.candidates() {
			return Ok(Flow::Continue);
		}
		let (maximum_output, parent_matrix_bytes, reservation) = {
			let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
			if parent.source.snapshot_id() != parent.bound.source_snapshot_id() {
				return Ok(Flow::Continue);
			}
			let maximum_output = max_output_for(
				parent.bound.instructions().len(),
				parent.source.limits().max_operations,
				"beam output",
			)?;
			let reservation = reserve_local(&parent.source, self.selection.ledger, 1_000_000)?;
			(maximum_output, parent.source.matrix_bytes(), reservation)
		};
		let reservation = match reservation {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(Flow::StopSearch);
			}
		};
		let options = ParityOptions {
			linear: LinearOptions {
				max_work: usize::try_from(reservation.maximum)
					.map_err(|_| Error::Budget("beam work"))?,
				// This pass accepts a total allowance. The parent keeps
				// its matrix payload admitted throughout the scratch lease.
				max_bytes: usize::try_from(reservation.lease.bytes())
					.map_err(|_| Error::StorageLimit)?
					.checked_add(parent_matrix_bytes)
					.ok_or(Error::StorageLimit)?,
				..LinearOptions::default()
			},
			..ParityOptions::default()
		};
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		let result =
			parent
				.source
				.parity_bound_candidate_from(&parent.bound, 0, options, maximum_output);
		self.bump_generated()?;
		let (candidate_bound, pass) = match result {
			Ok(value) => value,
			Err(Error::WorkLimit) if reservation.maximum == reservation.remaining => {
				self.stop_reason = StopReason::WorkLimit;
				return Ok(Flow::StopSearch);
			}
			Err(Error::WorkLimit | Error::StorageLimit | Error::Budget(_)) => {
				self.bump_exhaustion("beam generator reports")?;
				return Ok(Flow::Continue);
			}
			Err(Error::Unsupported(_)) => return Ok(Flow::Continue),
			Err(error) => return Err(error.into()),
		};
		reservation
			.work
			.commit(u64::try_from(pass.work).map_err(|_| Error::Budget("beam work"))?)?;
		if pass.accepted_windows == 0 {
			return Ok(Flow::Continue);
		}
		Ok(self.admit_proposal(
			Proposal::BoundParity {
				parent: index,
				bound: candidate_bound,
				kind: pass.claim().kind(),
				lease: reservation.lease,
			},
			pairs,
		)?)
	}

	#[cfg(feature = "workers")]
	fn run_zx(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		for expanded in [false, true] {
			let mut offset = 0usize;
			while offset < self.parent_len(index)? {
				if !self.worker_slot_available()
					|| self.report.worker_requests >= self.beam.workers().div_ceil(2)
				{
					break;
				}
				match self.step_zx(index, &mut offset, expanded, pairs, worker)? {
					Flow::Continue => (),
					Flow::StopParent => break,
					Flow::StopSearch => return Ok(Flow::StopSearch),
				}
			}
		}
		Ok(Flow::Continue)
	}

	#[cfg(feature = "workers")]
	fn step_zx(
		&mut self,
		index: usize,
		offset: &mut usize,
		expanded: bool,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		let (maximum_output, reservation) = {
			let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
			let maximum_output = max_output_for(
				parent.source.schedule().len(),
				parent.source.limits().max_operations,
				"beam output",
			)?;
			let reservation = reserve_worker(
				&parent.source,
				self.selection.ledger,
				WorkerWork::Fixed(1_000_000),
				worker.limits.bytes,
				worker.seed,
				self.report.worker_requests,
				"beam worker storage",
			)?;
			(maximum_output, reservation)
		};
		let reservation = match reservation {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(Flow::StopSearch);
			}
		};
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		let response = zx_generation(
			&parent.source,
			*offset,
			expanded,
			worker,
			reservation.seed,
			maximum_output,
		);
		self.bump_generated()?;
		let (candidate, pass) = match response {
			Ok(value) => value,
			Err(error) => return self.classify_zx_error(error),
		};
		let Some((_, end)) = pass.candidate_window else {
			return Ok(Flow::StopParent);
		};
		self.bump_worker_request("beam worker requests")?;
		*offset = end.max(
			offset
				.checked_add(1)
				.ok_or(Error::Budget("beam worker offset"))?,
		);
		if pass.accepted.is_empty() {
			return Ok(Flow::Continue);
		}
		let kind = pass.claim().kind();
		Ok(self.admit_proposal(
			Proposal::Zx {
				parent: index,
				source: candidate,
				certificates: pass.accepted,
				kind,
				lease: reservation.lease,
				proof: reservation.proof,
			},
			pairs,
		)?)
	}

	#[cfg(feature = "workers")]
	fn run_exact_mitm(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		let mut offset = 0usize;
		let mut requests = 0usize;
		while offset < self.parent_len(index)? {
			if !exact_mitm_hint(&self.pool.get(index).ok_or(Error::InvalidId)?.source)
				|| requests >= self.beam.workers().div_ceil(4)
				|| !self.worker_slot_available()
			{
				break;
			}
			match self.step_exact_mitm(index, &mut offset, &mut requests, pairs, worker)? {
				Flow::Continue => (),
				Flow::StopParent => break,
				Flow::StopSearch => return Ok(Flow::StopSearch),
			}
		}
		Ok(Flow::Continue)
	}

	#[cfg(feature = "workers")]
	fn step_exact_mitm(
		&mut self,
		index: usize,
		offset: &mut usize,
		requests: &mut usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		let (max_output, reservation) = {
			let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
			let max_output = max_output_for(
				parent.source.schedule().len(),
				parent.source.limits().max_operations,
				"beam exact output",
			)?;
			let reservation = reserve_worker(
				&parent.source,
				self.selection.ledger,
				WorkerWork::Allowance(1_000_000),
				worker.limits.bytes,
				worker.seed,
				self.report.worker_requests,
				"beam exact proof storage",
			)?;
			(max_output, reservation)
		};
		let reservation = match reservation {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(Flow::StopSearch);
			}
		};
		let search_limits = quest_optimizer_protocol::MitmLimits {
			max_work: reservation.maximum,
			..quest_optimizer_protocol::MitmLimits::for_qubits(2)
				.map_err(|_| Error::Budget("beam exact MITM limits"))?
		};
		self.bump_worker_request("beam worker request admissions")?;
		let response = self
			.pool
			.get(index)
			.ok_or(Error::InvalidId)?
			.source
			.clone()
			.exact_mitm_candidate_from(
				*offset,
				worker.client,
				reservation.seed,
				search_limits,
				worker.limits,
				max_output,
			);
		self.bump_generated()?;
		let (candidate, mut pass) = match response {
			Ok(value) => value,
			Err(error) => return self.classify_worker_error(error),
		};
		let work = reservation.work.ok_or(Error::InvalidId)?;
		let Some((start, end)) = pass.candidate_window else {
			work.commit(pass.local_work)?;
			self.refund_worker_request()?;
			return Ok(Flow::StopParent);
		};
		work.commit(reservation.maximum)?;
		*requests = requests
			.checked_add(1)
			.ok_or(Error::Budget("beam worker requests"))?;
		*offset = end.max(
			offset
				.checked_add(1)
				.ok_or(Error::Budget("beam exact offset"))?,
		);
		let outcome = pass.outcome.take().ok_or(Error::InvalidId)?;
		let Some(certificate) = self.record_mitm_outcome(MitmFamily::Exact, outcome, (start, end))
		else {
			return Ok(Flow::Continue);
		};
		let kind = pass.claim().kind();
		Ok(self.admit_proposal(
			Proposal::ExactMitm {
				parent: index,
				source: candidate,
				certificate,
				kind,
				lease: reservation.lease,
				proof: reservation.proof,
			},
			pairs,
		)?)
	}

	#[cfg(feature = "workers")]
	fn run_rotation_synthesis(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		if !matches!(
			self.config.approximation(),
			ApproximationMode::Local(_) | ApproximationMode::Global(_)
		) || !self.worker_slot_available()
		{
			return Ok(Flow::Continue);
		}
		let Some((approx, maximum_output, proof_limits, reservation)) =
			self.prepare_rotation_synthesis(index, worker)?
		else {
			return Ok(
				if matches!(
					self.stop_reason,
					StopReason::WorkLimit | StopReason::StorageLimit
				) {
					Flow::StopSearch
				} else {
					Flow::Continue
				},
			);
		};
		self.bump_worker_request("beam worker requests")?;
		self.bump_generated()?;
		let response = self
			.pool
			.get(index)
			.ok_or(Error::InvalidId)?
			.source
			.clone()
			.synthesize_rotations(
				worker.client,
				approx.epsilon,
				reservation.seed,
				proof_limits,
			);
		let (candidate, pass) = match response {
			Ok(value) => value,
			Err(error) => return self.classify_worker_error(error),
		};
		if pass.rotations.len() != 1 || candidate.schedule().len() > maximum_output {
			return Err(Error::Budget("beam synthesis output").into());
		}
		if matches!(self.config.approximation(), ApproximationMode::Global(_))
			&& pass.operator_error_bound().is_none()
		{
			return Err(Error::Budget("beam global synthesis proof").into());
		}
		let certificate = pass.rotations.into_iter().next().ok_or(Error::InvalidId)?;
		Ok(self.admit_proposal(
			Proposal::RotationSynthesis {
				parent: index,
				source: candidate,
				certificate,
				next_error: approx.next_error,
				lease: reservation.lease,
				proof: reservation.proof,
				arithmetic: approx.arithmetic,
			},
			pairs,
		)?)
	}

	#[cfg(feature = "workers")]
	fn prepare_rotation_synthesis(
		&mut self,
		index: usize,
		worker: WorkerContext<'_>,
	) -> Result<
		Option<(
			ApproxAdmissionValues,
			usize,
			quest_math::Limits,
			super::admission::WorkerReservation,
		)>,
	> {
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		if parent.source.parameters().len() != 0 || rotation_count(&parent.source) != 1 {
			return Ok(None);
		}
		let approx = match reserve_approx_allowance(
			parent,
			self.config,
			1,
			worker,
			self.selection.ledger,
			&mut self.report,
		)? {
			ApproxAdmission::Admitted(value) => value,
			ApproxAdmission::Skip => return Ok(None),
			ApproxAdmission::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(None);
			}
		};
		let len = parent.source.schedule().len();
		let maximum_output =
			max_output_for(len, parent.source.limits().max_operations, "beam output")?;
		let retained_other = len.checked_sub(1).ok_or(Error::Budget("beam output"))?;
		let available_output = maximum_output
			.checked_sub(retained_other)
			.ok_or(Error::Budget("beam output"))?;
		if available_output == 0 {
			return Ok(None);
		}
		let mut proof_limits = worker.limits;
		proof_limits.gates = proof_limits.gates.min(available_output);
		let reservation = match reserve_worker(
			&parent.source,
			self.selection.ledger,
			WorkerWork::Fixed(1_000_000),
			proof_limits.bytes,
			worker.seed,
			self.report.worker_requests,
			"beam proof storage",
		)? {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(None);
			}
		};
		Ok(Some((
			ApproxAdmissionValues {
				epsilon: approx.epsilon,
				next_error: approx.next_error,
				arithmetic: approx.arithmetic,
			},
			maximum_output,
			proof_limits,
			reservation,
		)))
	}

	#[cfg(feature = "workers")]
	fn run_approx_mitm(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		if !matches!(
			self.config.approximation(),
			ApproximationMode::Local(_) | ApproximationMode::Global(_)
		) {
			return Ok(Flow::Continue);
		}
		let mut offset = 0usize;
		while offset < self.parent_len(index)? {
			if !self.worker_slot_available() {
				break;
			}
			match self.step_approx_mitm(index, &mut offset, pairs, worker)? {
				Flow::Continue => (),
				Flow::StopParent => break,
				Flow::StopSearch => return Ok(Flow::StopSearch),
			}
		}
		Ok(Flow::Continue)
	}

	#[cfg(feature = "workers")]
	fn prepare_approx_mitm(
		&mut self,
		index: usize,
		worker: WorkerContext<'_>,
	) -> Result<std::result::Result<(f64, RBig, usize, super::admission::WorkerReservation), Flow>>
	{
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		let count = rotation_count(&parent.source);
		if count == 0 || parent.source.parameters().len() != 0 {
			return Ok(Err(Flow::StopParent));
		}
		let approx = match reserve_approx_allowance(
			parent,
			self.config,
			count,
			worker,
			self.selection.ledger,
			&mut self.report,
		)? {
			ApproxAdmission::Admitted(value) => value,
			ApproxAdmission::Skip => return Ok(Err(Flow::StopParent)),
			ApproxAdmission::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(Err(Flow::StopSearch));
			}
		};
		drop(approx.arithmetic);
		let maximum_output = max_output_for(
			parent.source.schedule().len(),
			parent.source.limits().max_operations,
			"beam approx output",
		)?;
		let reservation = match reserve_worker(
			&parent.source,
			self.selection.ledger,
			WorkerWork::Allowance(1_000_000),
			worker.limits.bytes,
			worker.seed,
			self.report.worker_requests,
			"beam approx proof storage",
		)? {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.stop_reason = reason;
				return Ok(Err(Flow::StopSearch));
			}
		};
		Ok(Ok((
			approx.epsilon,
			approx.next_error,
			maximum_output,
			reservation,
		)))
	}

	#[cfg(feature = "workers")]
	fn step_approx_mitm(
		&mut self,
		index: usize,
		offset: &mut usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		let (epsilon, next_error, maximum_output, reservation) =
			match self.prepare_approx_mitm(index, worker)? {
				Ok(value) => value,
				Err(flow) => return Ok(flow),
			};
		let search_limits = quest_optimizer_protocol::MitmLimits {
			max_work: reservation.maximum,
			..quest_optimizer_protocol::MitmLimits::for_qubits(1)
				.map_err(|_| Error::Budget("beam approx MITM limits"))?
		};
		self.bump_worker_request("beam worker request admissions")?;
		let response = self
			.pool
			.get(index)
			.ok_or(Error::InvalidId)?
			.source
			.clone()
			.approx_mitm_candidate_from(
				*offset,
				worker.client,
				epsilon.to_bits(),
				reservation.seed,
				search_limits,
				worker.limits,
				maximum_output,
			);
		self.bump_generated()?;
		let (candidate, mut pass) = match response {
			Ok(value) => value,
			Err(error) => return self.classify_worker_error(error),
		};
		let work = reservation.work.ok_or(Error::InvalidId)?;
		let Some((start, end)) = pass.candidate_window else {
			work.commit(pass.local_work)?;
			self.refund_worker_request()?;
			return Ok(Flow::StopParent);
		};
		work.commit(reservation.maximum)?;
		*offset = end.max(
			offset
				.checked_add(1)
				.ok_or(Error::Budget("beam approx offset"))?,
		);
		let outcome = pass.outcome.take().ok_or(Error::InvalidId)?;
		let Some(certificate) = self.record_mitm_outcome(MitmFamily::Approx, outcome, (start, end))
		else {
			return Ok(Flow::Continue);
		};
		Ok(self.admit_proposal(
			Proposal::ApproxMitm {
				parent: index,
				source: candidate,
				certificate,
				next_error,
				lease: reservation.lease,
				proof: reservation.proof,
			},
			pairs,
		)?)
	}

	/// Single checked admission path: deduplicates when required, binds
	/// against parent authority, scores, attaches typed evidence to its actual
	/// bound snapshot, and hands the candidate to strict incumbent selection.
	fn admit_proposal(&mut self, proposal: Proposal, pairs: &[(ParameterId, f64)]) -> Result<Flow> {
		match proposal {
			Proposal::LocalIdeal {
				parent,
				source,
				kind,
				lease,
			} => {
				let parent_entry = self.pool.get(parent).ok_or(Error::InvalidId)?;
				match is_duplicate_ideal(&self.pool, parent_entry, &source, self.selection.ledger) {
					Ok(true) => return Ok(Flow::Continue),
					Ok(false) => (),
					Err(error) => {
						self.stop_reason = budget_stop(error)?;
						return Ok(Flow::StopParent);
					}
				}
				self.admit_ideal(
					parent,
					source,
					kind,
					lease,
					pairs,
					Flow::StopParent,
					#[cfg(feature = "workers")]
					AttachedEvidence::None,
				)
			}
			Proposal::BoundParity {
				parent,
				bound,
				kind,
				lease,
			} => self.admit_bound_parity(parent, bound, kind, lease),
			#[cfg(feature = "workers")]
			other => self.admit_worker_proposal(other, pairs),
		}
	}

	#[cfg(feature = "workers")]
	fn admit_worker_proposal(
		&mut self,
		proposal: Proposal,
		pairs: &[(ParameterId, f64)],
	) -> Result<Flow> {
		let (parent, source, kind, lease, evidence) = match proposal {
			Proposal::Zx {
				parent,
				source,
				certificates,
				kind,
				lease,
				proof,
			} => (
				parent,
				source,
				kind,
				lease,
				AttachedEvidence::Exact {
					certificates,
					proof,
				},
			),
			Proposal::ExactMitm {
				parent,
				source,
				certificate,
				kind,
				lease,
				proof,
			} => (
				parent,
				source,
				kind,
				lease,
				AttachedEvidence::Exact {
					certificates: vec![certificate],
					proof,
				},
			),
			Proposal::RotationSynthesis {
				parent,
				source,
				certificate,
				next_error,
				lease,
				proof,
				arithmetic,
			} => (
				parent,
				source,
				certified_kind(self.config, &next_error)?,
				lease,
				AttachedEvidence::Rotation {
					certificate,
					next_error,
					proof,
					arithmetic,
				},
			),
			Proposal::ApproxMitm {
				parent,
				source,
				certificate,
				next_error,
				lease,
				proof,
			} => (
				parent,
				source,
				certified_kind(self.config, &next_error)?,
				lease,
				AttachedEvidence::Approx {
					certificate,
					next_error,
					proof,
				},
			),
			Proposal::LocalIdeal { .. } | Proposal::BoundParity { .. } => {
				return Err(Error::InvalidId);
			}
		};
		self.admit_ideal(
			parent,
			source,
			kind,
			lease,
			pairs,
			Flow::StopSearch,
			evidence,
		)
	}

	fn admit_bound_parity(
		&mut self,
		parent: usize,
		bound: BoundRegion,
		kind: PassClaim,
		lease: BudgetLease,
	) -> Result<Flow> {
		let parent_entry = self.pool.get(parent).ok_or(Error::InvalidId)?;
		match is_duplicate_bound(&self.pool, parent_entry, &bound, self.selection.ledger) {
			Ok(true) => return Ok(Flow::Continue),
			Ok(false) => (),
			Err(error) => {
				self.stop_reason = budget_stop(error)?;
				return Ok(Flow::StopSearch);
			}
		}
		let materialized = bound_as_ideal(&bound)?;
		let can_expand = materialized.is_some();
		let source = materialized.unwrap_or_else(|| parent_entry.source.as_ref().clone());
		#[cfg(feature = "workers")]
		let (exact_history, approx_history, error_bound) = parent_entry_clone(&self.pool, parent)?;
		self.finalize_candidate(
			parent,
			source,
			bound,
			kind,
			lease,
			!can_expand,
			#[cfg(feature = "workers")]
			exact_history,
			#[cfg(feature = "workers")]
			approx_history,
			#[cfg(feature = "workers")]
			error_bound,
		)
	}

	#[cfg_attr(
		feature = "workers",
		expect(
			clippy::too_many_arguments,
			reason = "Single checked ideal admission binds, scores and attaches typed evidence atomically"
		)
	)]
	fn admit_ideal(
		&mut self,
		parent: usize,
		source: QuantumRegion,
		kind: PassClaim,
		lease: BudgetLease,
		pairs: &[(ParameterId, f64)],
		on_bind_error: Flow,
		#[cfg(feature = "workers")] evidence: AttachedEvidence,
	) -> Result<Flow> {
		let bound = match self.bind_ideal_candidate(&source, pairs, parent) {
			Ok(value) => value,
			Err(error) => {
				self.stop_reason = budget_stop(error)?;
				return Ok(on_bind_error);
			}
		};
		#[cfg(feature = "workers")]
		let (exact_history, approx_history, error_bound, _arith) = {
			let (prev_exact, prev_approx, prev_error) = parent_entry_clone(&self.pool, parent)?;
			match evidence {
				AttachedEvidence::None => (prev_exact, prev_approx, prev_error, None),
				AttachedEvidence::Exact {
					certificates,
					proof,
				} => (
					attach_exact_history(prev_exact, bound.snapshot_id(), certificates, proof),
					prev_approx,
					prev_error,
					None,
				),
				AttachedEvidence::Rotation {
					certificate,
					next_error,
					proof,
					arithmetic,
				} => (
					prev_exact,
					Some(attach_approx_history(
						prev_approx,
						bound.snapshot_id(),
						ApproxEvidence::Synthesis(Arc::new(certificate)),
						proof,
					)),
					Some(next_error),
					Some(arithmetic),
				),
				AttachedEvidence::Approx {
					certificate,
					next_error,
					proof,
				} => (
					prev_exact,
					Some(attach_approx_history(
						prev_approx,
						bound.snapshot_id(),
						ApproxEvidence::Mitm(Arc::new(certificate)),
						proof,
					)),
					Some(next_error),
					None,
				),
			}
		};
		self.finalize_candidate(
			parent,
			source,
			bound,
			kind,
			lease,
			false,
			#[cfg(feature = "workers")]
			exact_history,
			#[cfg(feature = "workers")]
			approx_history,
			#[cfg(feature = "workers")]
			error_bound,
		)
	}

	fn bind_ideal_candidate(
		&self,
		candidate: &QuantumRegion,
		pairs: &[(ParameterId, f64)],
		parent: usize,
	) -> Result<BoundRegion> {
		let parent_bound = &self.pool.get(parent).ok_or(Error::InvalidId)?.bound;
		let binding_work = candidate.binding_work_estimate()?;
		let binding_allowance = self.selection.ledger.reserve_work_allowance(binding_work)?;
		let mut bound = candidate.clone().bind(pairs)?;
		bound.retain_source(
			parent_bound.source_snapshot_id(),
			parent_bound.binding_storage().clone(),
		)?;
		binding_allowance.commit(binding_work)?;
		Ok(bound)
	}

	#[cfg_attr(
		feature = "workers",
		expect(
			clippy::too_many_arguments,
			reason = "Final candidate admission transfers typed ownership and separate proof histories atomically"
		)
	)]
	fn finalize_candidate(
		&mut self,
		parent: usize,
		source: QuantumRegion,
		bound: BoundRegion,
		kind: PassClaim,
		lease: BudgetLease,
		bound_only: bool,
		#[cfg(feature = "workers")] exact_history: Option<Arc<super::worker::ExactHistory>>,
		#[cfg(feature = "workers")] approx_history: Option<Arc<super::worker::ApproxHistory>>,
		#[cfg(feature = "workers")] error_bound: Option<RBig>,
	) -> Result<Flow> {
		let scored =
			match score_generated(&source, &bound, lease, self.config, self.selection.ledger) {
				Ok(value) => value,
				Err(error) => {
					self.stop_reason = budget_stop(error)?;
					return Ok(Flow::StopSearch);
				}
			};
		let contender = Candidate {
			source: Box::new(source),
			bound,
			scored,
			parent: Some((parent, kind)),
			expanded: false,
			bound_only,
			#[cfg(feature = "workers")]
			exact_history,
			#[cfg(feature = "workers")]
			approx_history,
			#[cfg(feature = "workers")]
			error_bound,
		};
		if let Err(error) = self.selection.admit(
			contender,
			&mut self.pool,
			&mut self.report,
			&mut self.stop_reason,
		) {
			self.stop_reason = budget_stop(error)?;
			return Ok(Flow::StopSearch);
		}
		Ok(Flow::Continue)
	}

	fn publish(mut self) -> Result<BeamRun> {
		if self.stop_reason == StopReason::Complete {
			if self.report.unscorable_comparisons != 0 {
				self.stop_reason = StopReason::Unscorable;
			} else if self.report.generator_budget_exhaustions != 0 {
				self.stop_reason = StopReason::GeneratorLimit;
			} else if self.report.generated >= self.beam.candidates() {
				self.stop_reason = StopReason::CandidateLimit;
			} else if self
				.pool
				.iter()
				.any(|candidate| !candidate.expanded && !candidate.bound_only)
			{
				self.stop_reason = StopReason::RoundLimit;
			}
		}
		let best = self.selection.best;
		self.report.select_candidate(&self.pool, best)?;
		let selected = self.pool.swap_remove(best);
		#[cfg(feature = "workers")]
		self.report.retain_histories(
			selected.exact_history,
			selected.approx_history,
			selected.error_bound,
		);
		// The original ideal publication remains the binding and conversion authority.
		// A beam candidate is published only as a bound execution snapshot.
		let bound = selected.scored.terminal.unwrap_or(selected.bound);
		#[cfg(feature = "workers")]
		let mut allowances = selected.scored.ownership.publication;
		#[cfg(not(feature = "workers"))]
		let allowances = selected.scored.ownership.publication;
		#[cfg(feature = "workers")]
		if let Some(lease) = self.worker_report_allowance {
			allowances.push(lease);
		}
		Ok(BeamRun {
			input: OptimizerInput::Region {
				source: self.source,
				bound,
			},
			stop_reason: self.stop_reason,
			report: self.report,
			allowances,
		})
	}
}

#[cfg(feature = "workers")]
struct ApproxAdmissionValues {
	epsilon: f64,
	next_error: RBig,
	arithmetic: BudgetLease,
}

#[cfg(feature = "workers")]
type ParentHistories = (
	Option<Arc<super::worker::ExactHistory>>,
	Option<Arc<super::worker::ApproxHistory>>,
	Option<RBig>,
);

#[cfg(feature = "workers")]
fn parent_entry_clone(pool: &[Candidate], index: usize) -> Result<ParentHistories> {
	let entry = pool.get(index).ok_or(Error::InvalidId)?;
	Ok((
		entry.exact_history.clone(),
		entry.approx_history.clone(),
		entry.error_bound.clone(),
	))
}

fn max_output_for(len: usize, max_operations: usize, label: &'static str) -> Result<usize> {
	Ok(len
		.checked_add(64)
		.ok_or(Error::Budget(label))?
		.min(max_operations))
}
