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
#[cfg(feature = "workers")]
use super::schedule::{ModeCursor, ParentWorkerState};
use super::scoring::{
	Selection, budget_stop, forecast_stop, precedes, record_stop_reason, score_candidate,
	score_generated, terminal_stop,
};
#[cfg(feature = "workers")]
use super::trace::{
	BeamWorkerDisposition, BeamWorkerFamily, BeamWorkerTraceEntry, reserve_trace_storage,
};
#[cfg(feature = "workers")]
use super::worker::{
	ApproxEvidence, WorkerContext, attach_approx_history, attach_exact_history, exact_mitm_hint,
	mitm_status, record_worker_decline, rotation_count, single_rotation_offset, zx_generation,
};
#[cfg(feature = "workers")]
use crate::RBig;
#[cfg(feature = "workers")]
use crate::{ApproximationMode, BeamMitmStatus};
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
	StopSearch,
}

enum AdmissionOutcome {
	Continue(#[cfg(feature = "workers")] BeamWorkerDisposition),
	StopSearch(#[cfg(feature = "workers")] BeamWorkerDisposition),
}

#[cfg(feature = "workers")]
enum TurnOutcome {
	Dispatched(usize),
	NoDispatch,
	Blocked,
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
	next_seed: Option<u64>,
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
		let (worker, next_seed, worker_report_allowance) = if let Some(context) = worker {
			match reserve_trace_storage(
				ledger,
				beam.workers(),
				&mut report.worker_trace,
				&mut report.worker_failures,
			) {
				Ok(value) => (Some(context), Some(context.seed), Some(value)),
				Err(error @ Error::Budget("beam worker trace")) => return Err(error.into()),
				Err(error) => {
					stop_reason = budget_stop(error)?;
					(None, None, None)
				}
			}
		} else {
			(None, None, None)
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
			next_seed,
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
			#[cfg(feature = "workers")]
			let mut states = Vec::new();
			#[cfg(feature = "workers")]
			if self.worker.is_some() {
				states
					.try_reserve_exact(frontier.len())
					.map_err(|_| Error::Budget("beam worker states"))?;
			}
			for &index in &frontier {
				self.pool.get_mut(index).ok_or(Error::InvalidId)?.expanded = true;
				let pairs = self.parent_pairs(index)?;
				if matches!(self.run_local_generators(index, &pairs)?, Flow::StopSearch) {
					break 'rounds;
				}
				if matches!(self.run_bound_parity(index, &pairs)?, Flow::StopSearch) {
					break 'rounds;
				}
				#[cfg(feature = "workers")]
				if let Some(worker) = self.worker {
					let mut state = self.init_parent_worker_state(index)?;
					if matches!(
						self.run_worker_sweep(&mut state, &pairs, worker)?,
						Flow::StopSearch
					) {
						break 'rounds;
					}
					if state.has_active_mode() {
						states.push(state);
					}
				}
			}
			#[cfg(feature = "workers")]
			if let Some(worker) = self.worker
				&& matches!(self.repeat_worker_sweeps(states, worker)?, Flow::StopSearch)
			{
				break 'rounds;
			}
		}
		Ok(self.publish()?)
	}

	fn parent_pairs(&self, index: usize) -> Result<Vec<(ParameterId, f64)>> {
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		Ok(parent
			.source
			.parameters()
			.filter_map(|(id, _)| {
				parent
					.bound
					.binding_storage()
					.get(&id)
					.map(|value| (id, *value))
			})
			.collect())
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

	const fn record_stop_reason(&mut self, reason: StopReason) {
		record_stop_reason(&mut self.stop_reason, reason);
	}

	#[cfg(feature = "workers")]
	fn init_parent_worker_state(&self, parent: usize) -> Result<ParentWorkerState> {
		let entry = self.pool.get(parent).ok_or(Error::InvalidId)?;
		let len = entry.source.schedule().len();
		let has_explicit_edges = !entry.source.explicit_edges().is_empty();
		let approx_enabled = matches!(
			self.config.approximation(),
			ApproximationMode::Local(_) | ApproximationMode::Global(_)
		);
		let no_params = entry.source.parameters().len() == 0;
		let rot_count = if approx_enabled && no_params && !has_explicit_edges {
			rotation_count(&entry.source)
		} else {
			0
		};
		let exact_hint = !has_explicit_edges && exact_mitm_hint(&entry.source);
		Ok(ParentWorkerState {
			parent,
			len,
			zx_ordinary: ModeCursor::new(!has_explicit_edges, len),
			zx_expanded: ModeCursor::new(!has_explicit_edges, len),
			exact_mitm: ModeCursor::new(exact_hint, len),
			rotation_active: approx_enabled && no_params && !has_explicit_edges && rot_count == 1,
			approx_mitm: ModeCursor::new(
				approx_enabled && no_params && !has_explicit_edges && rot_count > 0,
				len,
			),
		})
	}

	#[cfg(feature = "workers")]
	fn repeat_worker_sweeps(
		&mut self,
		mut states: Vec<ParentWorkerState>,
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		while !states.is_empty() {
			if self.report.generated >= self.beam.candidates() {
				break;
			}
			if self.report.worker_requests >= self.beam.workers() {
				if self.any_state_eligible(&states, worker)? {
					self.record_stop_reason(StopReason::WorkerLimit);
				}
				break;
			}
			let mut any_progress = false;
			let mut cursor = 0usize;
			while cursor < states.len() {
				if self.report.generated >= self.beam.candidates() {
					break;
				}
				let parent = states.get(cursor).ok_or(Error::InvalidId)?.parent;
				let pairs = self.parent_pairs(parent)?;
				let mut state = *states.get(cursor).ok_or(Error::InvalidId)?;
				let before = state.snapshot();
				let flow = self.run_worker_sweep(&mut state, &pairs, worker)?;
				*states.get_mut(cursor).ok_or(Error::InvalidId)? = state;
				if matches!(flow, Flow::StopSearch) {
					return Ok(Flow::StopSearch);
				}
				if state.snapshot() != before {
					any_progress = true;
				}
				cursor = cursor.checked_add(1).ok_or(Error::Budget("beam sweep"))?;
			}
			states.retain(ParentWorkerState::has_active_mode);
			if !any_progress {
				break;
			}
		}
		Ok(Flow::Continue)
	}

	#[cfg(feature = "workers")]
	fn any_state_eligible(
		&self,
		states: &[ParentWorkerState],
		worker: WorkerContext<'_>,
	) -> CompilerResult<bool> {
		for state in states {
			if self.any_mode_eligible(state, worker)? {
				return Ok(true);
			}
		}
		Ok(false)
	}

	#[cfg(feature = "workers")]
	fn any_mode_eligible(
		&self,
		state: &ParentWorkerState,
		worker: WorkerContext<'_>,
	) -> CompilerResult<bool> {
		let source = &self.pool.get(state.parent).ok_or(Error::InvalidId)?.source;
		if !source.explicit_edges().is_empty() {
			return Ok(false);
		}
		if let ModeCursor::Active { offset } = state.zx_ordinary
			&& crate::workers::has_zx_window(source, offset, worker.limits)?
		{
			return Ok(true);
		}
		if let ModeCursor::Active { offset } = state.zx_expanded
			&& crate::workers::has_zx_window(source, offset, worker.limits)?
		{
			return Ok(true);
		}
		if let ModeCursor::Active { offset } = state.exact_mitm
			&& super::mitm::has_exact_mitm_window(source, offset, worker.limits)?
		{
			return Ok(true);
		}
		if state.rotation_active && self.rotation_mode_eligible(state.parent, worker)? {
			return Ok(true);
		}
		if let ModeCursor::Active { offset } = state.approx_mitm
			&& super::approx::has_approx_mitm_window(source, offset, worker.limits)?
		{
			return Ok(true);
		}
		Ok(false)
	}

	#[cfg(feature = "workers")]
	fn rotation_mode_eligible(&self, parent: usize, worker: WorkerContext<'_>) -> Result<bool> {
		let entry = self.pool.get(parent).ok_or(Error::InvalidId)?;
		if entry.source.parameters().len() != 0
			|| !entry.source.explicit_edges().is_empty()
			|| rotation_count(&entry.source) != 1
		{
			return Ok(false);
		}
		let budget = match self.config.approximation() {
			ApproximationMode::Local(value) | ApproximationMode::Global(value) => value.value(),
			ApproximationMode::Disabled => return Ok(false),
		};
		if matches!(self.config.approximation(), ApproximationMode::Global(_))
			&& !entry
				.source
				.occurrences()
				.iter()
				.all(|item| item.operation.exact_unitary())
		{
			return Ok(false);
		}
		let Some(spent) = entry.error_bound.as_ref() else {
			return Ok(false);
		};
		Ok(super::worker::admitted_epsilon(budget, spent, 1, worker.limits)?.is_some())
	}

	#[cfg(feature = "workers")]
	fn run_worker_sweep(
		&mut self,
		state: &mut ParentWorkerState,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<Flow> {
		if !state.has_active_mode() {
			return Ok(Flow::Continue);
		}
		if self.report.generated >= self.beam.candidates() {
			return Ok(Flow::Continue);
		}
		if self.report.worker_requests >= self.beam.workers() {
			if self.any_mode_eligible(state, worker)? {
				self.record_stop_reason(StopReason::WorkerLimit);
			}
			return Ok(Flow::Continue);
		}
		// 1. ZX turn: ordinary and expanded ZX share one turn per sweep, ordinary first.
		let mut try_expanded = false;
		match state.zx_ordinary {
			ModeCursor::Active { offset } => {
				match self.step_zx(state.parent, offset, false, pairs, worker)? {
					TurnOutcome::Dispatched(end) => {
						state.zx_ordinary.advance(offset, end, state.len)?;
					}
					TurnOutcome::NoDispatch => {
						state.zx_ordinary = ModeCursor::Retired;
						try_expanded = true;
					}
					TurnOutcome::Blocked => {
						if self.any_mode_eligible(state, worker)? {
							self.record_stop_reason(StopReason::WorkerLimit);
						}
						return Ok(Flow::Continue);
					}
					TurnOutcome::StopSearch => return Ok(Flow::StopSearch),
				}
			}
			ModeCursor::Retired => try_expanded = true,
		}
		if try_expanded && let ModeCursor::Active { offset } = state.zx_expanded {
			match self.step_zx(state.parent, offset, true, pairs, worker)? {
				TurnOutcome::Dispatched(end) => {
					state.zx_expanded.advance(offset, end, state.len)?;
				}
				TurnOutcome::NoDispatch => state.zx_expanded = ModeCursor::Retired,
				TurnOutcome::Blocked => {
					if self.any_mode_eligible(state, worker)? {
						self.record_stop_reason(StopReason::WorkerLimit);
					}
					return Ok(Flow::Continue);
				}
				TurnOutcome::StopSearch => return Ok(Flow::StopSearch),
			}
		}
		// 2. Exact meet-in-the-middle turn.
		if let ModeCursor::Active { offset } = state.exact_mitm {
			match self.step_exact_mitm(state.parent, offset, pairs, worker)? {
				TurnOutcome::Dispatched(end) => {
					state.exact_mitm.advance(offset, end, state.len)?;
				}
				TurnOutcome::NoDispatch => state.exact_mitm = ModeCursor::Retired,
				TurnOutcome::Blocked => {
					if self.any_mode_eligible(state, worker)? {
						self.record_stop_reason(StopReason::WorkerLimit);
					}
					return Ok(Flow::Continue);
				}
				TurnOutcome::StopSearch => return Ok(Flow::StopSearch),
			}
		}
		// 3. Rotation synthesis turn (at most once per parent).
		if state.rotation_active {
			match self.step_rotation_synthesis(state.parent, pairs, worker)? {
				TurnOutcome::Dispatched(_) | TurnOutcome::NoDispatch => {
					state.rotation_active = false;
				}
				TurnOutcome::Blocked => {
					if self.any_mode_eligible(state, worker)? {
						self.record_stop_reason(StopReason::WorkerLimit);
					}
					return Ok(Flow::Continue);
				}
				TurnOutcome::StopSearch => return Ok(Flow::StopSearch),
			}
		}
		// 4. Approximate meet-in-the-middle turn.
		if let ModeCursor::Active { offset } = state.approx_mitm {
			match self.step_approx_mitm(state.parent, offset, pairs, worker)? {
				TurnOutcome::Dispatched(end) => {
					state.approx_mitm.advance(offset, end, state.len)?;
				}
				TurnOutcome::NoDispatch => state.approx_mitm = ModeCursor::Retired,
				TurnOutcome::Blocked => {
					if self.any_mode_eligible(state, worker)? {
						self.record_stop_reason(StopReason::WorkerLimit);
					}
					return Ok(Flow::Continue);
				}
				TurnOutcome::StopSearch => return Ok(Flow::StopSearch),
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
	const fn worker_slot_available(&self) -> bool {
		self.report.generated < self.beam.candidates()
			&& self.report.worker_requests < self.beam.workers()
	}

	#[cfg(feature = "workers")]
	fn peek_seed(&self) -> Result<u64> {
		self.next_seed.ok_or(Error::Budget("beam worker seed"))
	}

	#[cfg(feature = "workers")]
	fn record_dispatch(
		&mut self,
		parent: usize,
		family: BeamWorkerFamily,
		seed: u64,
		window: Option<(usize, usize)>,
		disposition: BeamWorkerDisposition,
	) -> Result<()> {
		if self.report.worker_trace.len() >= self.beam.workers() {
			return Err(Error::Budget("beam worker trace"));
		}
		self.report.worker_requests = self
			.report
			.worker_requests
			.checked_add(1)
			.ok_or(Error::Budget("beam worker requests"))?;
		self.next_seed = seed.checked_add(1);
		self.report.worker_trace.push(BeamWorkerTraceEntry::new(
			self.report.rounds,
			parent,
			family,
			seed,
			window,
			disposition,
		));
		Ok(())
	}

	#[cfg(feature = "workers")]
	fn classify_worker_error(
		&mut self,
		parent: usize,
		family: BeamWorkerFamily,
		seed: u64,
		dispatched: Option<(usize, usize)>,
		error: crate::WorkerError,
	) -> CompilerResult<TurnOutcome> {
		match error {
			crate::WorkerError::Ordering => {
				if dispatched.is_some() {
					return Err(CompilerError::from(error));
				}
				Ok(TurnOutcome::NoDispatch)
			}
			crate::WorkerError::Budget(_) => {
				self.bump_exhaustion("beam generator reports")?;
				if let Some(window) = dispatched {
					self.record_dispatch(
						parent,
						family,
						seed,
						Some(window),
						BeamWorkerDisposition::RejectedAdmission,
					)?;
					Ok(TurnOutcome::Dispatched(window.1))
				} else {
					Ok(TurnOutcome::NoDispatch)
				}
			}
			crate::WorkerError::Worker(quest_optimizer_client::Error::Candidate {
				code,
				message,
			}) => {
				let window = dispatched.ok_or(Error::InvalidId)?;
				let (bounded_code, bounded_message) =
					record_worker_decline(&mut self.report, &code, &message)?;
				self.record_dispatch(
					parent,
					family,
					seed,
					Some(window),
					BeamWorkerDisposition::Declined {
						code: bounded_code,
						message: bounded_message,
					},
				)?;
				Ok(TurnOutcome::Dispatched(window.1))
			}
			crate::WorkerError::Worker(quest_optimizer_client::Error::Timeout) => {
				if let Some(window) = dispatched {
					self.record_dispatch(
						parent,
						family,
						seed,
						Some(window),
						BeamWorkerDisposition::Timeout,
					)?;
				}
				self.record_stop_reason(StopReason::Timeout);
				Ok(TurnOutcome::StopSearch)
			}
			other => Err(CompilerError::from(other)),
		}
	}

	#[cfg(feature = "workers")]
	fn record_mitm_outcome<T>(
		&mut self,
		family: MitmFamily,
		outcome: MitmResult<T>,
		window: (usize, usize),
	) -> (Option<T>, BeamMitmStatus) {
		let status = mitm_status(&outcome, window);
		match family {
			MitmFamily::Exact => self.report.exact_mitm_statuses.push(status.clone()),
			MitmFamily::Approx => self.report.approx_mitm_statuses.push(status.clone()),
		}
		if matches!(
			outcome,
			MitmResult::Incomplete { .. }
				| MitmResult::Unresolved { .. }
				| MitmResult::Exhausted { .. }
		) {
			self.record_stop_reason(StopReason::GeneratorLimit);
		}
		let certificate = match outcome {
			MitmResult::Candidate(certificate) => Some(certificate),
			_ => None,
		};
		(certificate, status)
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
					self.record_stop_reason(reason);
					return Ok(Flow::StopSearch);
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
					self.record_stop_reason(StopReason::WorkLimit);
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
				AdmissionOutcome::Continue(..) => (),
				AdmissionOutcome::StopSearch(..) => return Ok(Flow::StopSearch),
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
			if parent.source.snapshot_id() != parent.bound.source_snapshot_id()
				|| !parent.source.explicit_edges().is_empty()
			{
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
				self.record_stop_reason(reason);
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
				self.record_stop_reason(StopReason::WorkLimit);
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
		Ok(
			match self.admit_proposal(
				Proposal::BoundParity {
					parent: index,
					bound: candidate_bound,
					kind: pass.claim().kind(),
					lease: reservation.lease,
				},
				pairs,
			)? {
				AdmissionOutcome::Continue(..) => Flow::Continue,
				AdmissionOutcome::StopSearch(..) => Flow::StopSearch,
			},
		)
	}

	#[cfg(feature = "workers")]
	fn step_zx(
		&mut self,
		index: usize,
		offset: usize,
		expanded: bool,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<TurnOutcome> {
		if !self.worker_slot_available() {
			return Ok(TurnOutcome::Blocked);
		}
		let family = if expanded {
			BeamWorkerFamily::ZxExpanded
		} else {
			BeamWorkerFamily::ZxOrdinary
		};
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
				WorkerWork::Allowance(1_000_000),
				worker.limits.bytes,
				"beam worker storage",
			)?;
			(maximum_output, reservation)
		};
		let reservation = match reservation {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.record_stop_reason(reason);
				return Ok(TurnOutcome::StopSearch);
			}
		};
		let seed = self.peek_seed()?;
		let mut dispatched = None;
		let mut local_work = 0u64;
		let response = {
			let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
			zx_generation(
				&parent.source,
				offset,
				expanded,
				worker,
				seed,
				maximum_output,
				&mut dispatched,
				&mut local_work,
			)
		};
		self.bump_generated()?;
		let (candidate, pass) = match response {
			Ok(value) => value,
			Err(error) => {
				if dispatched.is_none()
					&& let Some(work) = reservation.work
				{
					work.commit(local_work.min(reservation.maximum))?;
				}
				return self.classify_worker_error(index, family, seed, dispatched, error);
			}
		};
		let work = reservation.work.ok_or(Error::InvalidId)?;
		let Some((start, end)) = dispatched else {
			work.commit(local_work.min(reservation.maximum))?;
			return Ok(TurnOutcome::NoDispatch);
		};
		work.commit(reservation.maximum)?;
		if pass.accepted.is_empty() {
			self.record_dispatch(
				index,
				family,
				seed,
				Some((start, end)),
				BeamWorkerDisposition::RejectedAdmission,
			)?;
			return Ok(TurnOutcome::Dispatched(end));
		}
		let kind = pass.claim().kind();
		Ok(self.commit_worker_proposal(
			index,
			family,
			seed,
			Some((start, end)),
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
	fn commit_worker_proposal(
		&mut self,
		index: usize,
		family: BeamWorkerFamily,
		seed: u64,
		window: Option<(usize, usize)>,
		proposal: Proposal,
		pairs: &[(ParameterId, f64)],
	) -> Result<TurnOutcome> {
		let next_offset = window.map_or(0, |(_, end)| end);
		match self.admit_proposal(proposal, pairs)? {
			AdmissionOutcome::Continue(disposition) => {
				self.record_dispatch(index, family, seed, window, disposition)?;
				Ok(TurnOutcome::Dispatched(next_offset))
			}
			AdmissionOutcome::StopSearch(disposition) => {
				self.record_dispatch(index, family, seed, window, disposition)?;
				Ok(TurnOutcome::StopSearch)
			}
		}
	}

	#[cfg(feature = "workers")]
	fn step_exact_mitm(
		&mut self,
		index: usize,
		offset: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<TurnOutcome> {
		if !self.worker_slot_available() {
			return Ok(TurnOutcome::Blocked);
		}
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
				"beam exact proof storage",
			)?;
			(max_output, reservation)
		};
		let reservation = match reservation {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.record_stop_reason(reason);
				return Ok(TurnOutcome::StopSearch);
			}
		};
		let seed = self.peek_seed()?;
		let search_limits = quest_optimizer_protocol::MitmLimits {
			max_work: reservation.maximum,
			..quest_optimizer_protocol::MitmLimits::for_qubits(2)
				.map_err(|_| Error::Budget("beam exact MITM limits"))?
		};
		let mut dispatched = None;
		let mut local_work = 0u64;
		let source = self.pool.get(index).ok_or(Error::InvalidId)?.source.clone();
		let response = super::mitm::exact_mitm_candidate_from_tracked(
			*source,
			offset,
			worker.client,
			seed,
			search_limits,
			worker.limits,
			max_output,
			&mut dispatched,
			&mut local_work,
		);
		self.bump_generated()?;
		let (candidate, mut pass) = match response {
			Ok(value) => value,
			Err(error) => {
				if dispatched.is_none()
					&& let Some(work) = reservation.work
				{
					work.commit(local_work.min(reservation.maximum))?;
				}
				return self.classify_worker_error(
					index,
					BeamWorkerFamily::ExactMitm,
					seed,
					dispatched,
					error,
				);
			}
		};
		let work = reservation.work.ok_or(Error::InvalidId)?;
		let Some((start, end)) = dispatched else {
			work.commit(pass.local_work.min(reservation.maximum))?;
			return Ok(TurnOutcome::NoDispatch);
		};
		work.commit(reservation.maximum)?;
		let outcome = pass.outcome.take().ok_or(Error::InvalidId)?;
		let (certificate, status) =
			self.record_mitm_outcome(MitmFamily::Exact, outcome, (start, end));
		let Some(certificate) = certificate else {
			self.record_dispatch(
				index,
				BeamWorkerFamily::ExactMitm,
				seed,
				Some((start, end)),
				BeamWorkerDisposition::MitmOutcome(status),
			)?;
			return Ok(TurnOutcome::Dispatched(end));
		};
		let kind = pass.claim().kind();
		Ok(self.commit_worker_proposal(
			index,
			BeamWorkerFamily::ExactMitm,
			seed,
			Some((start, end)),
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
	fn step_rotation_synthesis(
		&mut self,
		index: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<TurnOutcome> {
		if !matches!(
			self.config.approximation(),
			ApproximationMode::Local(_) | ApproximationMode::Global(_)
		) {
			return Ok(TurnOutcome::NoDispatch);
		}
		if !self.worker_slot_available() {
			return Ok(TurnOutcome::Blocked);
		}
		let Some(prepared) = self.prepare_rotation_synthesis(index, worker)? else {
			return Ok(
				if matches!(
					self.stop_reason,
					StopReason::WorkLimit | StopReason::StorageLimit
				) {
					TurnOutcome::StopSearch
				} else {
					TurnOutcome::NoDispatch
				},
			);
		};
		let seed = self.peek_seed()?;
		let mut dispatched = None;
		let source = self.pool.get(index).ok_or(Error::InvalidId)?.source.clone();
		let response = crate::workers::synthesize_rotations_tracked(
			*source,
			worker.client,
			prepared.approx.epsilon,
			seed,
			prepared.proof_limits,
			&mut dispatched,
		);
		self.bump_generated()?;
		let (candidate, pass) = match response {
			Ok(value) => value,
			Err(error) => {
				return self.classify_worker_error(
					index,
					BeamWorkerFamily::RotationSynthesis,
					seed,
					dispatched,
					error,
				);
			}
		};
		if dispatched.is_none() {
			return Ok(TurnOutcome::NoDispatch);
		}
		let window = dispatched.or(prepared.window);
		if pass.rotations.len() != 1 || candidate.schedule().len() > prepared.maximum_output {
			return Err(Error::Budget("beam synthesis output").into());
		}
		if matches!(self.config.approximation(), ApproximationMode::Global(_))
			&& pass.operator_error_bound().is_none()
		{
			return Err(Error::Budget("beam global synthesis proof").into());
		}
		let certificate = pass.rotations.into_iter().next().ok_or(Error::InvalidId)?;
		Ok(self.commit_worker_proposal(
			index,
			BeamWorkerFamily::RotationSynthesis,
			seed,
			window,
			Proposal::RotationSynthesis {
				parent: index,
				source: candidate,
				certificate,
				next_error: prepared.approx.next_error,
				lease: prepared.reservation.lease,
				proof: prepared.reservation.proof,
				arithmetic: prepared.approx.arithmetic,
			},
			pairs,
		)?)
	}

	#[cfg(feature = "workers")]
	fn prepare_rotation_synthesis(
		&mut self,
		index: usize,
		worker: WorkerContext<'_>,
	) -> Result<Option<PreparedRotationSynthesis>> {
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		if !parent.source.explicit_edges().is_empty() || parent.source.parameters().len() != 0 {
			return Ok(None);
		}
		let Some(offset) = single_rotation_offset(&parent.source) else {
			return Ok(None);
		};
		let window = offset.checked_add(1).map(|end| (offset, end));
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
				self.record_stop_reason(reason);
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
			"beam proof storage",
		)? {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.record_stop_reason(reason);
				return Ok(None);
			}
		};
		Ok(Some(PreparedRotationSynthesis {
			approx: ApproxAdmissionValues {
				epsilon: approx.epsilon,
				next_error: approx.next_error,
				arithmetic: approx.arithmetic,
			},
			window,
			maximum_output,
			proof_limits,
			reservation,
		}))
	}

	#[cfg(feature = "workers")]
	fn prepare_approx_mitm(
		&mut self,
		index: usize,
		worker: WorkerContext<'_>,
	) -> Result<
		std::result::Result<(f64, RBig, usize, super::admission::WorkerReservation), TurnOutcome>,
	> {
		let parent = self.pool.get(index).ok_or(Error::InvalidId)?;
		let count = rotation_count(&parent.source);
		if count == 0
			|| !parent.source.explicit_edges().is_empty()
			|| parent.source.parameters().len() != 0
		{
			return Ok(Err(TurnOutcome::NoDispatch));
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
			ApproxAdmission::Skip => return Ok(Err(TurnOutcome::NoDispatch)),
			ApproxAdmission::Stopped(reason) => {
				self.record_stop_reason(reason);
				return Ok(Err(TurnOutcome::StopSearch));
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
			"beam approx proof storage",
		)? {
			ReservationOutcome::Admitted(value) => value,
			ReservationOutcome::Stopped(reason) => {
				self.record_stop_reason(reason);
				return Ok(Err(TurnOutcome::StopSearch));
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
		offset: usize,
		pairs: &[(ParameterId, f64)],
		worker: WorkerContext<'_>,
	) -> CompilerResult<TurnOutcome> {
		if !self.worker_slot_available() {
			return Ok(TurnOutcome::Blocked);
		}
		let (epsilon, next_error, maximum_output, reservation) =
			match self.prepare_approx_mitm(index, worker)? {
				Ok(value) => value,
				Err(outcome) => return Ok(outcome),
			};
		let seed = self.peek_seed()?;
		let search_limits = quest_optimizer_protocol::MitmLimits {
			max_work: reservation.maximum,
			..quest_optimizer_protocol::MitmLimits::for_qubits(1)
				.map_err(|_| Error::Budget("beam approx MITM limits"))?
		};
		let mut dispatched = None;
		let mut local_work = 0u64;
		let source = self.pool.get(index).ok_or(Error::InvalidId)?.source.clone();
		let response = super::approx::approx_mitm_candidate_from_tracked(
			*source,
			offset,
			worker.client,
			epsilon.to_bits(),
			seed,
			search_limits,
			worker.limits,
			maximum_output,
			&mut dispatched,
			&mut local_work,
		);
		self.bump_generated()?;
		let (candidate, mut pass) = match response {
			Ok(value) => value,
			Err(error) => {
				if dispatched.is_none()
					&& let Some(work) = reservation.work
				{
					work.commit(local_work.min(reservation.maximum))?;
				}
				return self.classify_worker_error(
					index,
					BeamWorkerFamily::ApproxMitm,
					seed,
					dispatched,
					error,
				);
			}
		};
		let work = reservation.work.ok_or(Error::InvalidId)?;
		let Some((start, end)) = dispatched else {
			work.commit(pass.local_work.min(reservation.maximum))?;
			return Ok(TurnOutcome::NoDispatch);
		};
		work.commit(reservation.maximum)?;
		let outcome = pass.outcome.take().ok_or(Error::InvalidId)?;
		let (certificate, status) =
			self.record_mitm_outcome(MitmFamily::Approx, outcome, (start, end));
		let Some(certificate) = certificate else {
			self.record_dispatch(
				index,
				BeamWorkerFamily::ApproxMitm,
				seed,
				Some((start, end)),
				BeamWorkerDisposition::MitmOutcome(status),
			)?;
			return Ok(TurnOutcome::Dispatched(end));
		};
		Ok(self.commit_worker_proposal(
			index,
			BeamWorkerFamily::ApproxMitm,
			seed,
			Some((start, end)),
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
	fn admit_proposal(
		&mut self,
		proposal: Proposal,
		pairs: &[(ParameterId, f64)],
	) -> Result<AdmissionOutcome> {
		match proposal {
			Proposal::LocalIdeal {
				parent,
				source,
				kind,
				lease,
			} => {
				let parent_entry = self.pool.get(parent).ok_or(Error::InvalidId)?;
				match is_duplicate_ideal(&self.pool, parent_entry, &source, self.selection.ledger) {
					Ok(true) => {
						return Ok(AdmissionOutcome::Continue(
							#[cfg(feature = "workers")]
							BeamWorkerDisposition::Duplicate,
						));
					}
					Ok(false) => (),
					Err(error) => {
						self.record_stop_reason(budget_stop(error)?);
						return Ok(AdmissionOutcome::StopSearch(
							#[cfg(feature = "workers")]
							BeamWorkerDisposition::RejectedAdmission,
						));
					}
				}
				self.admit_ideal(
					parent,
					source,
					kind,
					lease,
					pairs,
					false,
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
	) -> Result<AdmissionOutcome> {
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
		self.admit_ideal(parent, source, kind, lease, pairs, true, evidence)
	}

	fn admit_bound_parity(
		&mut self,
		parent: usize,
		bound: BoundRegion,
		kind: PassClaim,
		lease: BudgetLease,
	) -> Result<AdmissionOutcome> {
		let parent_entry = self.pool.get(parent).ok_or(Error::InvalidId)?;
		match is_duplicate_bound(&self.pool, parent_entry, &bound, self.selection.ledger) {
			Ok(true) => {
				return Ok(AdmissionOutcome::Continue(
					#[cfg(feature = "workers")]
					BeamWorkerDisposition::Duplicate,
				));
			}
			Ok(false) => (),
			Err(error) => {
				self.record_stop_reason(budget_stop(error)?);
				return Ok(AdmissionOutcome::StopSearch(
					#[cfg(feature = "workers")]
					BeamWorkerDisposition::RejectedAdmission,
				));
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
		stop_on_bind_error: bool,
		#[cfg(feature = "workers")] evidence: AttachedEvidence,
	) -> Result<AdmissionOutcome> {
		let bound = match self.bind_ideal_candidate(&source, pairs, parent) {
			Ok(value) => value,
			Err(error) => {
				self.record_stop_reason(budget_stop(error)?);
				return Ok(if stop_on_bind_error {
					AdmissionOutcome::StopSearch(
						#[cfg(feature = "workers")]
						BeamWorkerDisposition::RejectedAdmission,
					)
				} else {
					AdmissionOutcome::Continue(
						#[cfg(feature = "workers")]
						BeamWorkerDisposition::RejectedAdmission,
					)
				});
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
	) -> Result<AdmissionOutcome> {
		let scored =
			match score_generated(&source, &bound, lease, self.config, self.selection.ledger) {
				Ok(value) => value,
				Err(error) => {
					self.record_stop_reason(budget_stop(error)?);
					return Ok(AdmissionOutcome::StopSearch(
						#[cfg(feature = "workers")]
						BeamWorkerDisposition::RejectedAdmission,
					));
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
		match self.selection.admit(
			contender,
			&mut self.pool,
			&mut self.report,
			&mut self.stop_reason,
		) {
			Ok(improves) => {
				#[cfg(not(feature = "workers"))]
				let _ = improves;
				Ok(AdmissionOutcome::Continue(
					#[cfg(feature = "workers")]
					if improves {
						BeamWorkerDisposition::AdmittedImproved
					} else {
						BeamWorkerDisposition::AdmittedNotImproved
					},
				))
			}
			Err(error) => {
				self.record_stop_reason(budget_stop(error)?);
				Ok(AdmissionOutcome::StopSearch(
					#[cfg(feature = "workers")]
					BeamWorkerDisposition::RejectedAdmission,
				))
			}
		}
	}

	fn publish(mut self) -> Result<BeamRun> {
		if self.report.unscorable_comparisons != 0 {
			self.record_stop_reason(StopReason::Unscorable);
		} else if self.report.generator_budget_exhaustions != 0 {
			self.record_stop_reason(StopReason::GeneratorLimit);
		} else if self.report.generated >= self.beam.candidates() {
			self.record_stop_reason(StopReason::CandidateLimit);
		} else if self
			.pool
			.iter()
			.any(|candidate| !candidate.expanded && !candidate.bound_only)
		{
			self.record_stop_reason(StopReason::RoundLimit);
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
struct PreparedRotationSynthesis {
	approx: ApproxAdmissionValues,
	window: Option<(usize, usize)>,
	maximum_output: usize,
	proof_limits: quest_math::Limits,
	reservation: super::admission::WorkerReservation,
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
