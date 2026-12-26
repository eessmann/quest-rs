//! Deterministic, bounded search over algebraic circuit publications.
#[cfg(feature = "workers")]
use crate::RBig;
use crate::Result;
use crate::{
	BoundRegion, BudgetLease, BudgetLedger, CompilerError, Error, FusedRegion, OptimizerSnapshot,
	PassClaim, QuantumRegion, ScopedClaim, StopReason, TargetForecast, TargetOptions,
	TerminalStatus,
};
use std::sync::Arc;

mod adapter;
mod admission;
#[cfg(feature = "workers")]
pub mod approx;
#[cfg(feature = "workers")]
pub mod mitm;
mod ownership;
mod path;
mod proposal;
mod publication;
#[cfg(feature = "workers")]
mod schedule;
mod scoring;
mod search;
#[cfg(feature = "workers")]
mod trace;
#[cfg(feature = "workers")]
mod worker;

pub use adapter::{
	bound_as_ideal as bound_as_ideal_region, structured_error as structured_compiler_error,
};
use ownership::Candidate;
pub use ownership::reserve_candidate;
#[cfg(feature = "workers")]
pub use path::BeamCertificate;
#[cfg(feature = "workers")]
pub use trace::{BeamWorkerDisposition, BeamWorkerFamily, BeamWorkerTraceEntry};
#[cfg(feature = "workers")]
use worker::{ApproxEvidence, ApproxHistory, ExactHistory, WorkerContext};

const MAX_ROUNDS: usize = 8;
// One selected change per round and the final terminal treatment.
const MAX_STEPS: usize = MAX_ROUNDS + 1;

/// Immutable, validated search shape. All ceilings are hard maxima per request.
#[derive(Debug, Clone, Copy)]
pub struct BeamOptions {
	width: usize,
	rounds: usize,
	candidates: usize,
	workers: usize,
}
impl Default for BeamOptions {
	fn default() -> Self {
		Self {
			width: 4,
			rounds: MAX_ROUNDS,
			candidates: 128,
			workers: 16,
		}
	}
}
impl BeamOptions {
	/// # Errors
	/// Rejects zero or above-ceiling search bounds.
	pub fn new(width: usize, rounds: usize, candidates: usize, workers: usize) -> Result<Self> {
		let hard = Self::default();
		if width == 0
			|| width > hard.width
			|| rounds == 0
			|| rounds > hard.rounds
			|| candidates == 0
			|| candidates > hard.candidates
			|| workers == 0
			|| workers > hard.workers
		{
			return Err(Error::Budget("beam options"));
		}
		Ok(Self {
			width,
			rounds,
			candidates,
			workers,
		})
	}
	#[must_use]
	pub const fn width(self) -> usize {
		self.width
	}
	#[must_use]
	pub const fn rounds(self) -> usize {
		self.rounds
	}
	#[must_use]
	pub const fn candidates(self) -> usize {
		self.candidates
	}
	#[must_use]
	pub const fn workers(self) -> usize {
		self.workers
	}
}

/// Search accounting tied to the immutable original input publication.
#[derive(Debug, Clone)]
pub struct BeamReport {
	claim: ScopedClaim,
	selected_steps: Vec<ScopedClaim>,
	fusion: Option<crate::FusionStatus>,
	pub(crate) rounds: usize,
	pub(crate) generated: usize,
	pub(crate) admitted: usize,
	pub(crate) maximum_frontier_operations: usize,
	pub(crate) unscorable_comparisons: usize,
	pub(crate) generator_budget_exhaustions: usize,
	pub(crate) structured: Option<Arc<crate::StructuredPipelineReport>>,
	#[cfg(feature = "workers")]
	pub(crate) worker_requests: usize,
	#[cfg(feature = "workers")]
	pub(crate) worker_trace: Vec<BeamWorkerTraceEntry>,
	#[cfg(feature = "workers")]
	pub(crate) exact_regions: Vec<Arc<crate::ExactRegionCertificate>>,
	#[cfg(feature = "workers")]
	retained_exact_history: Option<Arc<ExactHistory>>,
	#[cfg(feature = "workers")]
	pub(crate) worker_failures: Vec<String>,
	#[cfg(feature = "workers")]
	pub(crate) worker_declines: usize,
	#[cfg(feature = "workers")]
	pub(crate) exact_mitm_statuses: Vec<BeamMitmStatus>,
	#[cfg(feature = "workers")]
	pub(crate) approx_mitm_statuses: Vec<BeamMitmStatus>,
	#[cfg(feature = "workers")]
	pub(crate) local_rotations: Vec<Arc<crate::RotationCertificate>>,
	#[cfg(feature = "workers")]
	pub(crate) approx_regions: Vec<Arc<crate::ApproxRegionCertificate>>,
	#[cfg(feature = "workers")]
	pub(crate) cumulative_error: Option<RBig>,
	#[cfg(feature = "workers")]
	retained_approx_history: Option<Arc<ApproxHistory>>,
}
impl BeamReport {
	#[must_use]
	pub const fn claim(&self) -> &ScopedClaim {
		&self.claim
	}
	/// Configured fusion limit or completion for the selected terminal pass.
	/// Returns `None` when no terminal fusion was attempted.
	#[must_use]
	pub const fn fusion_status(&self) -> Option<crate::FusionStatus> {
		self.fusion
	}
	/// Selected executable changes in application order. Trial terminal
	/// products on ancestors never contribute to an expanded candidate.
	#[must_use]
	pub fn selected_steps(&self) -> &[ScopedClaim] {
		&self.selected_steps
	}
	/// A whole-program bound requires checked composition across all steps.
	#[cfg(feature = "workers")]
	#[must_use]
	pub const fn operator_error_bound(&self) -> Option<&RBig> {
		if matches!(self.claim.kind(), PassClaim::GlobalCertified) {
			self.cumulative_error.as_ref()
		} else {
			None
		}
	}

	#[must_use]
	pub const fn rounds(&self) -> usize {
		self.rounds
	}
	#[must_use]
	pub const fn generated(&self) -> usize {
		self.generated
	}
	#[must_use]
	pub const fn admitted(&self) -> usize {
		self.admitted
	}
	#[must_use]
	pub const fn maximum_frontier_operations(&self) -> usize {
		self.maximum_frontier_operations
	}
	#[must_use]
	pub const fn unscorable_comparisons(&self) -> usize {
		self.unscorable_comparisons
	}
	#[must_use]
	pub const fn generator_budget_exhaustions(&self) -> usize {
		self.generator_budget_exhaustions
	}
	#[must_use]
	pub fn structured(&self) -> Option<&crate::StructuredPipelineReport> {
		self.structured.as_deref()
	}
	#[cfg(feature = "workers")]
	#[must_use]
	/// Actual dispatched worker requests under the shared hard cap.
	/// Missing windows and ordering exclusions do not consume a slot;
	/// declines and timeouts do.
	pub const fn worker_requests(&self) -> usize {
		self.worker_requests
	}
	#[cfg(feature = "workers")]
	#[must_use]
	/// Bounded ordered trace of actually dispatched worker requests, kept
	/// distinct from winner evidence on the finally published path.
	pub fn worker_trace(&self) -> &[BeamWorkerTraceEntry] {
		&self.worker_trace
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn exact_regions(&self) -> &[Arc<crate::ExactRegionCertificate>] {
		&self.exact_regions
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn worker_failures(&self) -> &[String] {
		&self.worker_failures
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub const fn worker_declines(&self) -> usize {
		self.worker_declines
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn exact_mitm_statuses(&self) -> &[BeamMitmStatus] {
		&self.exact_mitm_statuses
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn approx_mitm_statuses(&self) -> &[BeamMitmStatus] {
		&self.approx_mitm_statuses
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn local_rotations(&self) -> &[Arc<crate::RotationCertificate>] {
		&self.local_rotations
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn approx_regions(&self) -> &[Arc<crate::ApproxRegionCertificate>] {
		&self.approx_regions
	}
	#[cfg(feature = "workers")]
	#[must_use]
	/// Exact sum of local allowances on the selected path. This is a
	/// whole-program bound only when the outcome is `GlobalCertified`.
	pub const fn cumulative_error(&self) -> Option<&RBig> {
		self.cumulative_error.as_ref()
	}
}

/// Exact status of one optional MITM request; certificates on the published
/// path are retained separately in the corresponding report history.
#[cfg(feature = "workers")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeamMitmStatus {
	Candidate {
		window: (usize, usize),
	},
	NoCandidate {
		explored: u64,
	},
	Incomplete {
		reason: String,
		explored: u64,
	},
	Exhausted {
		explored: u64,
	},
	Unresolved {
		precision_bits: usize,
		explored: u64,
	},
}

/// Final region winner selected by target-directed beam search.
pub enum SelectedRegion {
	Bound(BoundRegion),
	Fused(FusedRegion),
}

pub struct RegionBeamRun {
	pub(crate) selected: SelectedRegion,
	pub(crate) stop_reason: StopReason,
	pub(crate) report: BeamReport,
	pub(crate) allowances: Vec<BudgetLease>,
	pub(crate) before_forecast: Option<TargetForecast>,
	pub(crate) after_forecast: Option<TargetForecast>,
	pub(crate) reordered: bool,
}

type CompilerResult<T> = std::result::Result<T, CompilerError>;

pub fn run_region(
	source: Box<QuantumRegion>,
	bound: BoundRegion,
	config: &TargetOptions,
	ledger: &BudgetLedger,
	beam: BeamOptions,
) -> CompilerResult<RegionBeamRun> {
	let report = publication::initial_report(OptimizerSnapshot::Bound(bound.snapshot_id()))?;
	search::SearchOwner::run_region(
		source,
		bound,
		config,
		ledger,
		beam,
		report,
		#[cfg(feature = "workers")]
		None,
	)
}

#[cfg(feature = "workers")]
#[expect(
	clippy::too_many_arguments,
	reason = "Passes immutable worker client, seed, and proof limits into the single private search owner"
)]
pub fn run_region_with_workers(
	source: Box<QuantumRegion>,
	bound: BoundRegion,
	config: &TargetOptions,
	ledger: &BudgetLedger,
	beam: BeamOptions,
	client: &crate::optimizer::Client,
	seed: u64,
	limits: quest_math::Limits,
) -> CompilerResult<RegionBeamRun> {
	let report = publication::initial_report(OptimizerSnapshot::Bound(bound.snapshot_id()))?;
	search::SearchOwner::run_region(
		source,
		bound,
		config,
		ledger,
		beam,
		report,
		Some(WorkerContext {
			client,
			seed,
			limits,
		}),
	)
}
