//! Bounded, pre-admitted trace of actually dispatched worker requests.
use crate::{BeamMitmStatus, BudgetCategory, BudgetLease, BudgetLedger, Error, Result};

/// Maximum Unicode scalar values retained for bounded worker diagnostic strings.
pub(super) const MAX_TRACE_TEXT_CHARS: usize = 256;

/// Worst-case UTF-8 byte allowance per worker slot for trace metadata and failure summary.
pub(super) const WORKER_REPORT_ENTRY_BYTES: usize = const {
	size_of::<BeamWorkerTraceEntry>() + size_of::<String>() + 3 * (MAX_TRACE_TEXT_CHARS * 4)
};

/// Worker family and ZX mode for one actually dispatched request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeamWorkerFamily {
	/// Ordinary (baseline) ZX simplification turn.
	ZxOrdinary,
	/// Expanded ZX rule turn.
	ZxExpanded,
	/// Exact meet-in-the-middle turn.
	ExactMitm,
	/// Single-rotation synthesis turn.
	RotationSynthesis,
	/// Approximate meet-in-the-middle turn.
	ApproxMitm,
}

/// Typed disposition of one dispatched worker request, kept distinct from
/// winner evidence on the finally published path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeamWorkerDisposition {
	/// Checked proposal admitted into the pool and strictly improved the incumbent.
	AdmittedImproved,
	/// Checked proposal admitted into the pool without beating the incumbent.
	AdmittedNotImproved,
	/// Checked proposal matched an existing pool entry with the same evidence.
	Duplicate,
	/// Checked proposal could not be bound or admitted under local resource limits.
	RejectedAdmission,
	/// Worker returned a non-candidate typed MITM outcome.
	MitmOutcome(BeamMitmStatus),
	/// Worker explicitly declined this candidate request.
	Declined { code: String, message: String },
	/// Worker exceeded its wall-time limit; request discarded.
	Timeout,
}

/// One ordered, bounded entry describing an actually dispatched worker request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamWorkerTraceEntry {
	round: usize,
	parent: usize,
	family: BeamWorkerFamily,
	seed: u64,
	window: Option<(usize, usize)>,
	disposition: BeamWorkerDisposition,
}

impl BeamWorkerTraceEntry {
	pub(super) const fn new(
		round: usize,
		parent: usize,
		family: BeamWorkerFamily,
		seed: u64,
		window: Option<(usize, usize)>,
		disposition: BeamWorkerDisposition,
	) -> Self {
		Self {
			round,
			parent,
			family,
			seed,
			window,
			disposition,
		}
	}

	/// One-based expansion round in which this request was dispatched.
	#[must_use]
	pub const fn round(&self) -> usize {
		self.round
	}

	/// Stable search-local parent ordinal (`0` is the initial input candidate).
	#[must_use]
	pub const fn parent(&self) -> usize {
		self.parent
	}

	/// Worker family and ZX mode for this turn.
	#[must_use]
	pub const fn family(&self) -> BeamWorkerFamily {
		self.family
	}

	/// Checked deterministic seed sent with this encoded request.
	#[must_use]
	pub const fn seed(&self) -> u64 {
		self.seed
	}

	/// Occurrence window `(start, end)` dispatched for this request, when applicable.
	#[must_use]
	pub const fn window(&self) -> Option<(usize, usize)> {
		self.window
	}

	/// Typed outcome of this request, distinct from final winner evidence.
	#[must_use]
	pub const fn disposition(&self) -> &BeamWorkerDisposition {
		&self.disposition
	}
}

/// Truncate diagnostic text to [`MAX_TRACE_TEXT_CHARS`] scalar values without slicing bytes.
pub(super) fn bounded_text(input: &str) -> Result<String> {
	let mut out = String::new();
	let byte_cap = const { MAX_TRACE_TEXT_CHARS * 4 };
	out.try_reserve_exact(byte_cap)
		.map_err(|_| Error::Budget("beam worker report"))?;
	out.extend(input.chars().take(MAX_TRACE_TEXT_CHARS));
	Ok(out)
}

/// Reserve ledger storage for the bounded trace and failure summaries before any dispatch.
pub(super) fn reserve_trace_storage(
	ledger: &BudgetLedger,
	worker_cap: usize,
	trace: &mut Vec<BeamWorkerTraceEntry>,
	failures: &mut Vec<String>,
) -> std::result::Result<BudgetLease, Error> {
	let bytes = worker_cap
		.checked_mul(WORKER_REPORT_ENTRY_BYTES)
		.ok_or(Error::Budget("beam worker report"))?;
	let lease = ledger.reserve(
		BudgetCategory::Worker,
		0,
		u64::try_from(bytes).map_err(|_| Error::Budget("beam worker report"))?,
	)?;
	trace
		.try_reserve_exact(worker_cap)
		.map_err(|_| Error::Budget("beam worker trace"))?;
	failures
		.try_reserve_exact(worker_cap)
		.map_err(|_| Error::Budget("beam worker report"))?;
	Ok(lease)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		ApproximationMode, BeamOptions, CostProfile, DeploymentKind, DeploymentSnapshot, Gate,
		OptimizationLimits, OptimizationOptions, OptimizationTarget, Optimizer,
		QuantumRegionBuilder,
	};
	use googletest::prelude::*;

	#[gtest]
	fn worker_free_search_never_allocates_trace_or_failure_buffers() -> googletest::Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		builder.gate(Gate::H, &[q], &[])?;
		builder.gate(Gate::H, &[q], &[])?;
		let deployment =
			DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
		let config = OptimizationOptions::new(
			OptimizationTarget::once(deployment, CostProfile::CliffordTV2)?,
			OptimizationLimits::default(),
			ApproximationMode::Disabled,
		)?;
		let outcome = Optimizer::from_region(builder.finish()?, &[], config)?
			.search(BeamOptions::default())?;
		let report = outcome.search_report().ok_or(Error::InvalidId)?;
		expect_eq!(report.worker_requests(), 0);
		expect_true!(report.worker_trace.is_empty());
		expect_eq!(report.worker_trace.capacity(), 0);
		expect_true!(report.worker_failures.is_empty());
		expect_eq!(report.worker_failures.capacity(), 0);
		Ok(())
	}
}
